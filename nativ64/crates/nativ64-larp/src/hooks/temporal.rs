//! LARP_NATIVE_RENDER=1 uses TAA2 for AA at output size when LARP_UPSCALER is
//! off. Wide output already sets that scale as part of its atomic profile.
use nativ64::image_patch::{Patch, PatchSet, Patcher};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Scale {
    Native,
    Stock,
    Provider { ignored: bool },
}

impl Scale {
    pub(super) fn select(wide: bool, external: bool, native_requested: bool) -> Self {
        if external {
            Self::Provider {
                ignored: native_requested,
            }
        } else if wide || native_requested {
            Self::Native
        } else {
            Self::Stock
        }
    }

    pub(super) fn description(&self) -> &'static str {
        match self {
            Self::Native => "1.0 for TAA2 (native, upscaler off)",
            Self::Stock => "0.667 for TAA2 (title upscale)",
            Self::Provider { ignored: true } => {
                "provider-selected when active (LARP_NATIVE_RENDER=1 ignored: external upscaler requested)"
            }
            Self::Provider { ignored: false } => {
                "provider-selected when active (external upscaler requested)"
            }
        }
    }
}

// Mode 6 stores this immediate in +0x90 and the max with its model scale in
// +0x94. Its size methods at 0x7e9440 and 0x7e9380 multiply the output
// dimensions by those fields. Neither reads the legacy UI dimensions.
pub(super) fn patch() -> Patch {
    Patch::new(
        "temporal scale",
        0x028f_1e7e,
        &(2.0f32 / 3.0).to_le_bytes(),
        &1f32.to_le_bytes(),
    )
}

pub(super) fn install(p: &mut Patcher, reviewed: bool) -> Result<(), String> {
    if !reviewed {
        return Err("source PE SHA-256 does not match 1.0.2.1".into());
    }
    p.apply(&PatchSet {
        name: "native_taa2".into(),
        patches: vec![patch()],
    })
    .map_err(|why| why.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_matches_retail_immediate() {
        let patch = patch();
        assert_eq!((patch.rva, patch.offset), (0x028f_1e7e, 0));
        assert_eq!(patch.expect, [0xab, 0xaa, 0x2a, 0x3f]);
        assert_eq!(patch.write, [0x00, 0x00, 0x80, 0x3f]);
    }

    #[test]
    fn only_native_requests_or_wide_output_use_native_taa2() {
        for (size, wide) in [
            (None, false),
            (Some((3840, 2160)), false),
            (Some((2560, 1440)), false),
            (Some((2560, 1080)), true),
            (Some((3440, 1440)), true),
            (Some((5120, 1440)), true),
        ] {
            let is_wide = size.is_some_and(super::super::ultrawide::supports);
            assert_eq!(
                Scale::select(is_wide, false, false),
                if wide { Scale::Native } else { Scale::Stock }
            );
            assert_eq!(Scale::select(is_wide, false, true), Scale::Native);
            for requested in [false, true] {
                assert_eq!(
                    Scale::select(is_wide, true, requested),
                    Scale::Provider { ignored: requested }
                );
            }
        }
    }
}
