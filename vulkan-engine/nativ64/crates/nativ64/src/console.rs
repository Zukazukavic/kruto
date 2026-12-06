//! The console model a run tells the title, from `NATIV64_CONSOLE_MODE` alone (parsed once in
//! [`api_ms_win_core_registry`](crate::api_ms_win_core_registry)).
//!
//! The title learns the model from the registry value `ConsoleMode` (0x64 Series X, 0x60
//! Series S; missing, a PC). Everything else on this path that differs between the two models
//! asks [`current`]:
//! - XMem's title memory (`nativ64-gpu`'s `xmem`): the limits `XMemGetWorkingSetStatistics`
//!   reports and the most `XMemTransferMemory` hands back ([`Model::title_memory`]).
//! - The renderer of `NATIV64_D3D12=victory` (`nativ64-victory`), told the model before its
//!   first device; its DXGI adapter description reports that model's memory.
//!
//! Unset, the registry value stays missing and everything else is Series X, as before. A
//! number other than 0x60 is answered by the registry as given and is Series X elsewhere.
//!
//! Series X on both models: XG's tiling (the 32-pipe layout; the renderer reads textures with
//! the same one), the display modes, the system ids.

use crate::api_ms_win_core_registry::{self as registry, ConsoleMode, CONSOLE_MODE_VAR};

const MIB: usize = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Model {
    SeriesX,
    SeriesS,
}

impl Model {
    pub const fn name(self) -> &'static str {
        match self {
            Model::SeriesX => "Series X",
            Model::SeriesS => "Series S",
        }
    }

    /// The title's memory in bytes, (GPU-optimal, standard). Series X: 13.5 GiB, 10 GiB of
    /// it GPU-optimal. Series S: one range of 7,776 MiB (the published figure for a title in
    /// console mode), counted as standard.
    pub const fn title_memory(self) -> (usize, usize) {
        match self {
            Model::SeriesX => (10_240 * MIB, 3_584 * MIB),
            Model::SeriesS => (0, 7_776 * MIB),
        }
    }
}

/// The model for a `ConsoleMode` answer (`None`: unset).
pub fn model_for(console_mode: Option<u32>) -> Model {
    if console_mode == Some(registry::SERIES_S) {
        Model::SeriesS
    } else {
        Model::SeriesX
    }
}

/// This run's model.
pub fn current() -> Model {
    model_for(registry::console_mode().map(|m| m.value))
}

/// The lines for the start of a run: the model and every place that follows it, and a warning
/// for a number that is neither model's. `renderer`: the D3D12 layer told the model, if any.
pub fn start_lines(mode: Option<&ConsoleMode>, renderer: Option<&str>) -> Vec<String> {
    let model = model_for(mode.map(|m| m.value));
    let switch = mode.map_or(format!("{CONSOLE_MODE_VAR} unset"), |m| {
        format!("{CONSOLE_MODE_VAR}={}", m.word)
    });
    let value = mode.map_or("missing (the title takes a PC)".to_string(), |m| {
        format!("{:#x}", m.value)
    });
    let (gpu_optimal, standard) = model.title_memory();
    let d3d12 = renderer.map_or("D3D12 layer nativ64-gpu's, which has no model".to_string(), |r| {
        format!("renderer ({r}) told {}", model.name())
    });
    let mut lines = vec![format!(
        "nativ64: console {} ({switch}): registry ConsoleMode {value}; XMem title memory {} MiB, \
         {} MiB of it GPU-optimal; {d3d12}",
        model.name(),
        (gpu_optimal + standard) / MIB,
        gpu_optimal / MIB,
    )];
    if let Some(m) = mode.filter(|m| m.value != registry::SERIES_X && m.value != registry::SERIES_S) {
        lines.push(format!(
            "nativ64: warning: {CONSOLE_MODE_VAR}={} is neither {:#x} (Series X) nor {:#x} \
             (Series S): the registry answers {:#x}, everything else is told Series X",
            m.word,
            registry::SERIES_X,
            registry::SERIES_S,
            m.value
        ));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api_ms_win_core_registry::parse_console_mode;

    fn mode(word: &str) -> ConsoleMode {
        parse_console_mode(Some(word)).unwrap().unwrap()
    }

    #[test]
    fn only_the_series_s_value_is_series_s() {
        assert_eq!(model_for(None), Model::SeriesX);
        assert_eq!(model_for(Some(0x64)), Model::SeriesX);
        assert_eq!(model_for(Some(0x60)), Model::SeriesS);
        assert_eq!(model_for(Some(0x61)), Model::SeriesX);
        assert_eq!(model_for(Some(0)), Model::SeriesX);
        assert_eq!(model_for(Some(mode("series-s").value)), Model::SeriesS);
        assert_eq!(model_for(Some(mode("96").value)), Model::SeriesS);
        assert_eq!(model_for(Some(mode("series-x").value)), Model::SeriesX);
    }

    #[test]
    fn title_memory_per_model() {
        // the figures XMem reported before the switch existed
        assert_eq!(Model::SeriesX.title_memory(), (10 << 30, (13 << 30 | 1 << 29) - (10 << 30)));
        assert_eq!(Model::SeriesS.title_memory(), (0, 7_776 << 20));
    }

    #[test]
    fn the_start_line_names_every_place() {
        let unset = start_lines(None, Some("nativ64-victory"));
        assert_eq!(
            unset,
            ["nativ64: console Series X (NATIV64_CONSOLE_MODE unset): registry ConsoleMode \
              missing (the title takes a PC); XMem title memory 13824 MiB, 10240 MiB of it \
              GPU-optimal; renderer (nativ64-victory) told Series X"]
        );
        let s = start_lines(Some(&mode("series-s")), Some("nativ64-victory"));
        assert_eq!(
            s,
            ["nativ64: console Series S (NATIV64_CONSOLE_MODE=series-s): registry ConsoleMode \
              0x60; XMem title memory 7776 MiB, 0 MiB of it GPU-optimal; renderer \
              (nativ64-victory) told Series S"]
        );
        let x = start_lines(Some(&mode("series-x")), None);
        assert_eq!(x.len(), 1);
        assert!(x[0].starts_with("nativ64: console Series X (NATIV64_CONSOLE_MODE=series-x): registry ConsoleMode 0x64;"));
        assert!(x[0].ends_with("; D3D12 layer nativ64-gpu's, which has no model"));
        // another number: answered, Series X elsewhere, one warning
        let other = start_lines(Some(&mode("0x61")), Some("nativ64-victory"));
        assert_eq!(other.len(), 2);
        assert!(other[0].contains("console Series X (NATIV64_CONSOLE_MODE=0x61): registry ConsoleMode 0x61;"));
        assert!(other[1].starts_with("nativ64: warning: NATIV64_CONSOLE_MODE=0x61 is neither 0x64"));
        assert_eq!(start_lines(Some(&mode("100")), None).len(), 1);
    }
}
