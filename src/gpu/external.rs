// 外の GPU の絵（§11 外の GPU の絵）
// OS の動画の仕組みが GPU の上に解いた絵を、CPU を通さずに wgpu のテクスチャとして包む
// macOS は IOSurface を Metal で、Windows は D3D11 の共有の NT ハンドルを DirectX 12 で開く。それ以外の組み合わせは Err

#[cfg(any(target_vendor = "apple", windows))]
use std::ffi::c_void;
#[cfg(target_vendor = "apple")]
use std::ptr::NonNull;

use crate::error::LonasError;

// OS ごとの絵の札。持ち主は使う側で、Lonas は import_external_image の中で読むだけ（写しは作らない）
// 形は B, G, R, A 各 8 ビット・1 枚。色は sRGB の値として扱う（register_texture_rgba と同じ）
#[non_exhaustive]
#[derive(Copy, Clone, Debug)]
pub enum ExternalImage {
    // IOSurfaceRef（AVFoundation の CVPixelBuffer の CVPixelBufferGetIOSurface）。ピクセルの形は 'BGRA'、平面は 1 枚
    #[cfg(target_vendor = "apple")]
    IoSurface(NonNull<c_void>),
    // D3D11 のテクスチャを共有した NT ハンドル（IDXGIResource1::CreateSharedHandle）。DXGI_FORMAT_B8G8R8A8_UNORM・1 枚・MSAA なし
    // ハンドルは Lonas が開いた後も使う側のもの（閉じるのは使う側）
    #[cfg(windows)]
    D3D11SharedHandle(*mut c_void),
}

// import_external_image で包んだ絵。ResourceManager::register_external_texture / update_external_texture に渡す
// 同じ絵（同じ IOSurface・共有ハンドル）の中身だけを書き換えて使い回すなら、包み直さずに clone を渡せる（§11 外の GPU の絵）
// 中身は wgpu のテクスチャ 1 つ（元の絵を参照し続ける。写しではない）。Send のため、別のスレッドの ResourceManager にも渡せる
#[derive(Clone, Debug)]
pub struct ExternalFrame {
    texture: wgpu::Texture,
}

impl ExternalFrame {
    // 絵の大きさ（ピクセル）
    pub fn size(&self) -> (u32, u32) {
        (self.texture.width(), self.texture.height())
    }

    pub(crate) fn texture(&self) -> &wgpu::Texture {
        &self.texture
    }

    // 読み終えた絵を、外の API が書ける状態に戻す。DirectX 12 では PRESENT が COMMON（D3D11 と共有する資源の、渡す時の状態）
    pub(crate) fn release(&self, encoder: &mut wgpu::CommandEncoder) {
        encoder.transition_resources(
            std::iter::empty(),
            std::iter::once(wgpu::TextureTransition { texture: &self.texture, selector: None, state: wgpu::TextureUses::PRESENT }),
        );
    }
}

// 外の絵を包むテクスチャの形。読むのはアトラスへ写す描画だけ
#[cfg(any(target_vendor = "apple", windows))]
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;

#[cfg(any(target_vendor = "apple", windows))]
fn descriptor(width: u32, height: u32) -> wgpu::TextureDescriptor<'static> {
    wgpu::TextureDescriptor {
        label: Some("Lonas external image"),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        usage: wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    }
}

#[cfg(any(target_vendor = "apple", windows))]
fn unsupported(reason: impl Into<String>) -> LonasError {
    LonasError::UnsupportedExternalImage { reason: reason.into() }
}

// macOS・Windows 以外では ExternalImage に値がなく、呼ばれない
#[cfg_attr(not(any(target_vendor = "apple", windows)), allow(unused_variables))]
pub(crate) fn import(device: &wgpu::Device, image: ExternalImage) -> Result<ExternalFrame, LonasError> {
    match image {
        #[cfg(target_vendor = "apple")]
        ExternalImage::IoSurface(surface) => import_io_surface(device, surface),
        #[cfg(windows)]
        ExternalImage::D3D11SharedHandle(handle) => import_d3d11_shared_handle(device, handle),
    }
}

#[cfg(target_vendor = "apple")]
fn import_io_surface(device: &wgpu::Device, surface: NonNull<c_void>) -> Result<ExternalFrame, LonasError> {
    use objc2_io_surface::IOSurfaceRef;
    use objc2_metal::{MTLDevice, MTLPixelFormat, MTLTextureDescriptor, MTLTextureType, MTLTextureUsage};

    // 'BGRA'（kCVPixelFormatType_32BGRA）
    const BGRA: u32 = u32::from_be_bytes(*b"BGRA");

    // SAFETY: 使う側が生きている IOSurfaceRef を渡す（ExternalImage::IoSurface の約束）
    let surface: &IOSurfaceRef = unsafe { surface.cast::<IOSurfaceRef>().as_ref() };

    if surface.pixel_format() != BGRA {
        let format = surface.pixel_format().to_be_bytes();
        return Err(unsupported(format!("IOSurface のピクセルの形が 'BGRA' ではありません（'{}'）", String::from_utf8_lossy(&format))));
    }

    if surface.plane_count() > 1 {
        return Err(unsupported(format!("IOSurface の平面が {} 枚あります（1 枚の BGRA だけ使えます）", surface.plane_count())));
    }

    let (width, height) = (surface.width() as u32, surface.height() as u32);

    if width == 0 || height == 0 {
        return Err(unsupported("IOSurface の大きさが 0 です"));
    }

    // SAFETY: as_hal の間、hal のデバイスを wgpu の外で使わない。作った MTLTexture はすぐに wgpu へ渡す
    let raw = unsafe {
        let Some(hal) = device.as_hal::<wgpu::hal::api::Metal>() else {
            return Err(unsupported("IOSurface は Metal のバックエンドでだけ使えます"));
        };
        let descriptor =
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(MTLPixelFormat::BGRA8Unorm, width as usize, height as usize, false);
        descriptor.setUsage(MTLTextureUsage::ShaderRead);

        hal.raw_device().newTextureWithDescriptor_iosurface_plane(&descriptor, surface, 0)
    };
    let Some(raw) = raw else {
        return Err(unsupported("IOSurface から Metal のテクスチャを作れません"));
    };

    // SAFETY: raw は上の device で作った、BGRA8Unorm・2D・1 枚・ミップマップなしのテクスチャ。descriptor と同じ形
    let texture = unsafe {
        let hal_texture = wgpu::hal::metal::Device::texture_from_raw(
            raw,
            FORMAT,
            MTLTextureType::Type2D,
            1,
            1,
            wgpu::hal::CopyExtent { width, height, depth: 1 },
            None,
        );

        device.create_texture_from_hal::<wgpu::hal::api::Metal>(hal_texture, &descriptor(width, height), wgpu::TextureUses::RESOURCE)
    };

    Ok(ExternalFrame { texture })
}

#[cfg(windows)]
fn import_d3d11_shared_handle(device: &wgpu::Device, handle: *mut c_void) -> Result<ExternalFrame, LonasError> {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_DIMENSION_TEXTURE2D, ID3D12Resource};
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_TYPELESS, DXGI_FORMAT_B8G8R8A8_UNORM};

    // SAFETY: as_hal の間、hal のデバイスを wgpu の外で使わない。開いた資源はすぐに wgpu へ渡す
    let resource = unsafe {
        let Some(hal) = device.as_hal::<wgpu::hal::api::Dx12>() else {
            return Err(unsupported("D3D11 の共有ハンドルは DirectX 12 のバックエンドでだけ使えます"));
        };
        let mut resource: Option<ID3D12Resource> = None;

        hal.raw_device()
            .OpenSharedHandle(HANDLE(handle), &mut resource)
            .map_err(|error| unsupported(format!("D3D11 の共有ハンドルを DirectX 12 で開けません: {error}")))?;

        resource.ok_or_else(|| unsupported("D3D11 の共有ハンドルを DirectX 12 で開けません"))?
    };
    // SAFETY: resource は開いたばかりの有効な ID3D12Resource
    let desc = unsafe { resource.GetDesc() };

    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || desc.DepthOrArraySize != 1 || desc.SampleDesc.Count != 1 {
        return Err(unsupported("共有されたテクスチャが、1 枚の 2D のテクスチャではありません（配列・MSAA は使えません）"));
    }

    if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM && desc.Format != DXGI_FORMAT_B8G8R8A8_TYPELESS {
        return Err(unsupported(format!("共有されたテクスチャの形が B8G8R8A8_UNORM ではありません（{:?}）", desc.Format)));
    }

    let (width, height) = (desc.Width as u32, desc.Height);
    let mip_level_count = u32::from(desc.MipLevels.max(1));

    // SAFETY: resource は上の device で開いた、B8G8R8A8・2D・1 枚・MSAA なしのテクスチャ。D3D11 から開いた資源は COMMON の状態にある
    let texture = unsafe {
        let hal_texture = wgpu::hal::dx12::Device::texture_from_raw(
            resource,
            FORMAT,
            wgpu::TextureDimension::D2,
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count,
            1,
        );
        let mut descriptor = descriptor(width, height);
        descriptor.mip_level_count = mip_level_count;

        device.create_texture_from_hal::<wgpu::hal::api::Dx12>(hal_texture, &descriptor, wgpu::TextureUses::UNINITIALIZED)
    };

    Ok(ExternalFrame { texture })
}
