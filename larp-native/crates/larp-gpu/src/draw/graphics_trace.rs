//! Keep the draw on the recorded list, inside its original queries and with
//! the exact raster and input bindings. ExecuteIndirect supplies just the
//! unresolved roots and the terminal draw. The prefix resolves and retains
//! each version at its step in submission order. Only the GPU ever writes the
//! argument buffer, including between repeated executions in the same batch.
use super::*;

pub(super) enum Arguments<'a> {
    Direct(&'a [u32]),
    Indirect {
        buffer: &'a ID3D12Resource,
        offset: u64,
        stride: u32,
        max: u32,
        count: Option<(&'a ID3D12Resource, u64)>,
    },
}

/// A handled trace need not have recorded a command (`max == 0`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TraceIssue { NoOp, Issued }

impl State {
    pub(super) fn traced_draw(
        &mut self,
        list: &HostList,
        kind: D3D12_INDIRECT_ARGUMENT_TYPE,
        draw: Arguments<'_>,
    ) -> Option<TraceIssue> {
        let (root, pso) = self.trace_program.take()?;
        let views = std::mem::take(&mut self.trace_views);
        let mut args = Vec::new();
        for v in &views {
            let mut srv = D3D12_INDIRECT_ARGUMENT_DESC {
                Type: D3D12_INDIRECT_ARGUMENT_TYPE_SHADER_RESOURCE_VIEW,
                ..Default::default()
            };
            srv.Anonymous.ShaderResourceView.RootParameterIndex = v.srv;
            args.push(srv);
            if let Some(index) = v.array {
                let mut uav = D3D12_INDIRECT_ARGUMENT_DESC {
                    Type: D3D12_INDIRECT_ARGUMENT_TYPE_UNORDERED_ACCESS_VIEW,
                    ..Default::default()
                };
                uav.Anonymous.UnorderedAccessView.RootParameterIndex = index;
                args.push(uav);
            }
        }
        let header = 8 * args.len() as u32;
        let tail = match kind {
            D3D12_INDIRECT_ARGUMENT_TYPE_DRAW => 16,
            D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED => 20,
            D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH => 12,
            _ => unreachable!(),
        };
        let size = header + tail;
        args.push(D3D12_INDIRECT_ARGUMENT_DESC {
            Type: kind,
            ..Default::default()
        });
        let desc = D3D12_COMMAND_SIGNATURE_DESC {
            ByteStride: size,
            NumArgumentDescs: args.len() as u32,
            pArgumentDescs: args.as_ptr(),
            NodeMask: 0,
        };
        let host = crate::host::host()?;
        let mut signature: Option<ID3D12CommandSignature> = None;
        unsafe {
            host.device
                .CreateCommandSignature(&desc, &root, &mut signature)
        }
        .ok()?;
        let signature = signature?;
        let words = match draw {
            Arguments::Direct(d) => d.to_vec(),
            Arguments::Indirect { .. } => Vec::new(),
        };
        let upload_bytes = u64::from(header) + 4 * words.len() as u64;
        let buffer = host.uav_buffer(crate::hostmem::Pool::RayTracing, upload_bytes)?;
        let target = buffer.clone();
        let read_state = match draw {
            Arguments::Direct(_) => D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
            Arguments::Indirect { .. } => D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        };
        list.keep(&buffer);
        list.keep(&signature);
        let (record, max, count) = match draw {
            Arguments::Direct(d) => {
                assert_eq!(size_of_val(d), tail as usize);
                (buffer, 1, None)
            }
            Arguments::Indirect {
                buffer: guest,
                offset,
                stride,
                max,
                count,
            } => {
                if max == 0 {
                    return Some(TraceIssue::NoOp);
                }
                let record = host.uav_buffer(
                    crate::hostmem::Pool::RayTracing,
                    u64::from(max) * u64::from(size),
                )?;
                crate::rt::pack_draws(
                    list, &buffer, guest, offset, stride, &record, header, tail, max, count,
                )?;
                // The pack pass only changed the compute roots and PSO.
                self.host_roots[1] = 0;
                unsafe { list.list.SetPipelineState(&pso) };
                list.keep(&record);
                (record, max, count)
            }
        };
        list.defer_prefix(move |prefix| {
            let (src, offset, _, mut ptr) =
                prefix.scratch_view(upload_bytes).unwrap_or_else(|| {
                    crate::host::fail(format_args!("no upload for graphics trace operands"))
                });
            // SAFETY: this occurrence owns the upload; prefix holds both the
            // structure and its matching instance array through completion.
            unsafe {
                for v in &views {
                    let (tlas, array) = v.source.resolve(prefix, &v.hash);
                    for address in [Some(tlas), v.array.map(|_| array)].into_iter().flatten() {
                        ptr.cast::<u64>().write_unaligned(address);
                        ptr = ptr.add(8);
                    }
                }
                ptr.copy_from_nonoverlapping(words.as_ptr().cast(), words.len() * 4);
                prefix
                    .list
                    .CopyBufferRegion(&target, 0, &*src, offset, upload_bytes);
                prefix.list.ResourceBarrier(&[crate::host::transition(
                    &target,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    read_state,
                )]);
            }
        });
        // Both argument buffers return to COMMON, including when a repeated
        // occurrence follows in the same ExecuteCommandLists call.
        unsafe {
            list.list.ExecuteIndirect(
                &signature,
                max,
                &record,
                0,
                count.map(|(b, _)| &**b),
                count.map_or(0, |(_, at)| at),
            );
            list.list.ResourceBarrier(&[crate::host::transition(
                &record,
                D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
                D3D12_RESOURCE_STATE_COMMON,
            )]);
        }
        Some(TraceIssue::Issued)
    }
}
