//! HDR10 presentation (`LARP_HDR=1`): queries the host display's HDR luminance
//! via `IDXGIOutput6::GetDesc1` for `XDisplayTryEnableHdrMode` and configures
//! the swap chain color space (`DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020`).
//!
//! Ported from Darner (`host/hdr.rs`, GPL-3.0-or-later).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_OUTPUT_DESC1, IDXGIFactory1, IDXGIOutput6, IDXGISwapChain3,
};
use windows::core::Interface;

static HDR_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Whether HDR10 output was opted in via `LARP_HDR=1`.
pub fn hdr_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LARP_HDR").is_ok_and(|v| asked_on(&v))
            || std::env::var("DARNER_HDR").is_ok_and(|v| asked_on(&v))
    })
}

/// Whether a `LARP_HDR` value asks for HDR10: `1`, the spaces around it
/// left out (a cmd line's `set LARP_HDR=1 && ...` leaves `1 `, which kept
/// HDR off with nothing said), as `LARP_HDR_PAPER_WHITE` is read.
fn asked_on(value: &str) -> bool {
    value.trim() == "1"
}

#[cfg(test)]
mod tests {
    use super::asked_on;

    #[test]
    fn hdr_is_asked_for_by_1_with_spaces_around_it() {
        // `set LARP_HDR=1 && larp.exe ...` in cmd leaves `1 `.
        for v in ["1", "1 ", " 1", "\t1\r\n"] {
            assert!(asked_on(v), "{v:?} asks for HDR");
        }
        for v in ["", "0", " 0 ", "10", "on"] {
            assert!(!asked_on(v), "{v:?} does not");
        }
    }
}

/// Whether the swap chain is currently presenting in HDR10 (PQ / BT.2020).
pub fn hdr_active() -> bool {
    HDR_ACTIVE.load(Ordering::Relaxed)
}

/// SDR UI paper white brightness in nits on an HDR10 output (`LARP_HDR_PAPER_WHITE`, 80..=500, default 150).
pub fn paper_white() -> f32 {
    static NITS: OnceLock<f32> = OnceLock::new();
    *NITS.get_or_init(|| {
        std::env::var("LARP_HDR_PAPER_WHITE")
            .or_else(|_| std::env::var("DARNER_HDR_PAPER_WHITE"))
            .ok()
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(150.0)
            .clamp(80.0, 500.0)
    })
}

fn output_desc() -> Option<DXGI_OUTPUT_DESC1> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let adapter = factory.EnumAdapters1(0).ok()?;
        let output = adapter.EnumOutputs(0).ok()?;
        let output6: IDXGIOutput6 = output.cast().ok()?;
        output6.GetDesc1().ok()
    }
}

/// Host display HDR luminance `[min, max, max_full_frame]` in nits when
/// `LARP_HDR=1` and the Windows display is in HDR mode.
pub fn display_info() -> Option<[f32; 3]> {
    static INFO: OnceLock<Option<[f32; 3]>> = OnceLock::new();
    *INFO.get_or_init(|| {
        if !hdr_enabled() {
            return None;
        }
        let Some(d) = output_desc() else {
            tracing::warn!("HDR: could not query DXGI output; falling back to SDR");
            return None;
        };
        tracing::info!(
            color_space = d.ColorSpace.0,
            min_nits = d.MinLuminance,
            max_nits = d.MaxLuminance,
            max_full_nits = d.MaxFullFrameLuminance,
            "HDR display output queried via DXGI"
        );
        if d.ColorSpace != DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 {
            tracing::warn!(
                color_space = d.ColorSpace.0,
                "HDR: Windows display is not in HDR mode; falling back to SDR"
            );
            return None;
        }
        let override_max = std::env::var("LARP_HDR_MAX_NITS")
            .or_else(|_| std::env::var("DARNER_HDR_MAX_NITS"))
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .map(|n| n.clamp(200.0, 10_000.0));
        let min = if d.MinLuminance > 0.0 && d.MinLuminance.is_finite() {
            d.MinLuminance
        } else {
            0.001
        };
        let mut max = if d.MaxLuminance > 100.0 && d.MaxLuminance.is_finite() {
            d.MaxLuminance
        } else {
            1000.0
        };
        let mut max_full = if d.MaxFullFrameLuminance > 100.0 && d.MaxFullFrameLuminance.is_finite() {
            d.MaxFullFrameLuminance
        } else {
            max
        };
        if let Some(m) = override_max {
            max = m;
            max_full = max_full.min(m);
        }
        Some([min, max, max_full])
    })
}

/// Encodings understood by the presentation shader. The discriminants are
/// used in its root constants, not DXGI colour-space codes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub(crate) enum Encoding { Sdr, Pq, ScRgb }

impl Encoding {
    /// Preferred encoding, not evidence that a fresh chain accepted it.
    pub(crate) fn initial(format: DXGI_FORMAT) -> Self {
        if format == DXGI_FORMAT_R16G16B16A16_FLOAT { Self::ScRgb } else { Self::Sdr }
    }

    pub(crate) fn from_dxgi(space: DXGI_COLOR_SPACE_TYPE) -> Option<Self> {
        match space {
            DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709 => Some(Self::Sdr),
            DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 => Some(Self::Pq),
            DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709 => Some(Self::ScRgb),
            _ => None,
        }
    }

    fn dxgi(self) -> DXGI_COLOR_SPACE_TYPE {
        match self {
            Self::Sdr => DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
            Self::Pq => DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
            Self::ScRgb => DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709,
        }
    }
}

/// Record the requested encoding only if DXGI applied it. On a failed
/// reconfiguration draws must continue targeting the previous colour space.
pub(crate) fn apply_swap_chain(swap_chain: &IDXGISwapChain3, format: DXGI_FORMAT, previous: Option<Encoding>) -> windows::core::Result<Encoding> {
    let requested = if format == DXGI_FORMAT_R10G10B10A2_UNORM && display_info().is_some() {
        Encoding::Pq
    } else { Encoding::initial(format) };
    let actual = negotiate(requested, previous, |space| unsafe { swap_chain.SetColorSpace1(space.dxgi()) })?;
    HDR_ACTIVE.store(actual == Encoding::Pq, Ordering::Relaxed);
    if actual != requested {
        tracing::warn!(?requested, ?actual, "swap chain: colour space change refused");
    } else if actual == Encoding::Pq {
        tracing::info!("swap chain: HDR10 (DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020) active");
    }
    Ok(actual)
}

fn negotiate(requested: Encoding, previous: Option<Encoding>, mut set: impl FnMut(Encoding) -> windows::core::Result<()>) -> windows::core::Result<Encoding> {
    match set(requested) {
        Ok(()) => Ok(requested),
        Err(_) if previous.is_some() => Ok(previous.unwrap()),
        Err(_) if requested != Encoding::Sdr => set(Encoding::Sdr).map(|()| Encoding::Sdr),
        Err(error) => Err(error),
    }
}

#[test]
fn a_refused_colour_space_change_keeps_the_chains_previous_encoding() {
    for from in [Encoding::Sdr, Encoding::Pq, Encoding::ScRgb] {
        for to in [Encoding::Sdr, Encoding::Pq, Encoding::ScRgb] {
            assert_eq!(negotiate(to, Some(from), |_| Err(windows::core::Error::empty())).unwrap(), from);
            assert_eq!(negotiate(to, Some(from), |_| Ok(())).unwrap(), to);
        }
    }
}

#[test]
fn fresh_fp16_refusal_requires_an_accepted_fallback() {
    let mut calls = Vec::new();
    let requested = Encoding::initial(DXGI_FORMAT_R16G16B16A16_FLOAT);
    let encoding = negotiate(requested, None, |space| {
        calls.push(space);
        if space == Encoding::Sdr { Ok(()) } else { Err(windows::core::Error::empty()) }
    }).unwrap();
    assert_eq!(calls, [Encoding::ScRgb, Encoding::Sdr]);
    assert_eq!(encoding, Encoding::Sdr);
    assert!(negotiate(requested, None, |_| Err(windows::core::Error::empty())).is_err());
}
