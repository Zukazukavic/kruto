//! Typed DXGI format numbers from the console description.
use ash::vk::Format as F;

pub fn format(dxgi: u32) -> Option<F> {
    Some(match dxgi {
        2 => F::R32G32B32A32_SFLOAT,
        3 => F::R32G32B32A32_UINT,
        4 => F::R32G32B32A32_SINT,
        6 => F::R32G32B32_SFLOAT,
        7 => F::R32G32B32_UINT,
        8 => F::R32G32B32_SINT,
        10 => F::R16G16B16A16_SFLOAT,
        11 => F::R16G16B16A16_UNORM,
        12 => F::R16G16B16A16_UINT,
        13 => F::R16G16B16A16_SNORM,
        14 => F::R16G16B16A16_SINT,
        16 => F::R32G32_SFLOAT,
        17 => F::R32G32_UINT,
        18 => F::R32G32_SINT,
        20 => F::D32_SFLOAT_S8_UINT,
        24 => F::A2B10G10R10_UNORM_PACK32,
        25 => F::A2B10G10R10_UINT_PACK32,
        26 => F::B10G11R11_UFLOAT_PACK32,
        28 => F::R8G8B8A8_UNORM,
        29 => F::R8G8B8A8_SRGB,
        30 => F::R8G8B8A8_UINT,
        31 => F::R8G8B8A8_SNORM,
        32 => F::R8G8B8A8_SINT,
        34 => F::R16G16_SFLOAT,
        35 => F::R16G16_UNORM,
        36 => F::R16G16_UINT,
        37 => F::R16G16_SNORM,
        38 => F::R16G16_SINT,
        40 => F::D32_SFLOAT,
        41 => F::R32_SFLOAT,
        42 => F::R32_UINT,
        43 => F::R32_SINT,
        45 => F::D24_UNORM_S8_UINT,
        49 => F::R8G8_UNORM,
        50 => F::R8G8_UINT,
        51 => F::R8G8_SNORM,
        52 => F::R8G8_SINT,
        54 => F::R16_SFLOAT,
        55 => F::D16_UNORM,
        56 => F::R16_UNORM,
        57 => F::R16_UINT,
        58 => F::R16_SNORM,
        59 => F::R16_SINT,
        61 => F::R8_UNORM,
        62 => F::R8_UINT,
        63 => F::R8_SNORM,
        64 => F::R8_SINT,
        67 => F::E5B9G9R9_UFLOAT_PACK32,
        71 => F::BC1_RGBA_UNORM_BLOCK,
        72 => F::BC1_RGBA_SRGB_BLOCK,
        74 => F::BC2_UNORM_BLOCK,
        75 => F::BC2_SRGB_BLOCK,
        77 => F::BC3_UNORM_BLOCK,
        78 => F::BC3_SRGB_BLOCK,
        80 => F::BC4_UNORM_BLOCK,
        81 => F::BC4_SNORM_BLOCK,
        83 => F::BC5_UNORM_BLOCK,
        84 => F::BC5_SNORM_BLOCK,
        85 => F::R5G6B5_UNORM_PACK16,
        86 => F::A1R5G5B5_UNORM_PACK16,
        87 => F::B8G8R8A8_UNORM,
        91 => F::B8G8R8A8_SRGB,
        95 => F::BC6H_UFLOAT_BLOCK,
        96 => F::BC6H_SFLOAT_BLOCK,
        98 => F::BC7_UNORM_BLOCK,
        99 => F::BC7_SRGB_BLOCK,
        _ => return None,
    })
}
pub(crate) fn aspects(f: F) -> ash::vk::ImageAspectFlags {
    use ash::vk::ImageAspectFlags as A;
    match f {
        F::D16_UNORM | F::D32_SFLOAT => A::DEPTH,
        F::D24_UNORM_S8_UINT | F::D32_SFLOAT_S8_UINT => A::DEPTH | A::STENCIL,
        _ => A::COLOR,
    }
}

pub fn aspect_mask(f: F) -> ash::vk::ImageAspectFlags {
    aspects(f)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Numeric {
    Float,
    Uint,
    Sint,
}
pub fn numeric(dxgi: u32) -> Numeric {
    match dxgi {
        3 | 7 | 12 | 17 | 22 | 25 | 30 | 36 | 42 | 47 | 50 | 57 | 62 => Numeric::Uint,
        4 | 8 | 14 | 18 | 32 | 38 | 43 | 52 | 59 | 64 => Numeric::Sint,
        _ => Numeric::Float,
    }
}
