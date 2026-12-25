// サーフェス（ウィンドウ）ごとの状態（§8・§9・§11 複数ウィンドウ・深度バッファ）

use crate::config::{AlphaMode, AntiAliasing, MotionVectorFormat, PresentMode};
use crate::error::LonasError;
use crate::render::antialiasing::FrameTargets;
use crate::slots::SlotId;

// 発行元の GpuContext・番号・世代。remove_surface の後に番号が再利用されても、古い ID と区別できる（§11 複数ウィンドウ）
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct SurfaceId(pub(crate) SlotId);

enum Target {
    Window {
        surface: wgpu::Surface<'static>,
        config: wgpu::SurfaceConfiguration,
        supported_present_modes: Vec<wgpu::PresentMode>,
        pending_present_mode: Option<wgpu::PresentMode>,
        needs_configure: bool,
    },
    // ウィンドウのない描画先。GPU を使うテストで、描いた画像を読み戻すのに使う
    // ウィンドウのない描き先（GpuContext::add_offscreen）。描いた画像を read_pixels で読み戻せる
    Offscreen { texture: wgpu::Texture, format: wgpu::TextureFormat },
}

// そのフレームの描画先
pub(crate) struct Acquired {
    pub view: wgpu::TextureView,
    pub surface_texture: Option<wgpu::SurfaceTexture>,
}

pub(crate) struct SurfaceState {
    target: Target,
    // resize で通知された最新の大きさ。反映は次の begin_frame（§11 深度バッファのリサイズ時）
    requested_size: (u32, u32),
    // 描画先の大きさ（反映済み）
    current_size: (u32, u32),
    // 深度バッファ（サーフェスごとに 1 つ、§11 深度バッファ）とアンチエイリアスの描画先（§11 アンチエイリアス）
    targets: Option<FrameTargets>,
    pub anti_aliasing: AntiAliasing,
    pending_anti_aliasing: Option<AntiAliasing>,
    // MSAA の絵を、描画のパスの間だけ持つか（§11 MSAA の絵をパスの間だけ持つ）
    pub transient_msaa: bool,
    // TAA の履歴を捨てるか（§11 カメラのカット）。TAA は段階 8 で使う
    pub history_invalidated: bool,
    // このサーフェスのマスク（§10 切り取り）
    pub masks: super::mask::SurfaceMasks,
    // 描く解像度の倍率（§11 描く解像度）。1 ならサーフェスに直に描く
    render_scale: f32,
    pending_render_scale: Option<f32>,
    // 倍率が 1 でない時に描く、小さい絵。倍率が 1 なら持たない
    scaled: Option<ScaledImage>,
}

// 描く解像度の倍率が 1 でないサーフェスの、小さい絵（§11 描く解像度）
struct ScaledImage {
    size: (u32, u32),
    format: wgpu::TextureFormat,
    // view の元の絵
    _texture: wgpu::Texture,
    view: wgpu::TextureView,
}

impl SurfaceState {
    pub(crate) fn new(
        surface: wgpu::Surface<'static>,
        adapter: &wgpu::Adapter,
        width: u32,
        height: u32,
        present_mode: PresentMode,
        alpha_mode: AlphaMode,
        anti_aliasing: AntiAliasing,
    ) -> Result<Self, LonasError> {
        let capabilities = surface.get_capabilities(adapter);
        // 常に sRGB のフォーマットにする（§11 サーフェスのフォーマット）
        let format = capabilities
            .formats
            .iter()
            .copied()
            .find(|format| format.is_srgb())
            .ok_or(LonasError::UnsupportedSurfaceFormat)?;
        let present_mode = resolve_present_mode(present_mode, &capabilities.present_modes)?;
        let alpha_mode = resolve_alpha_mode(alpha_mode, &capabilities.alpha_modes)?;
        let mut config = surface
            .get_default_config(adapter, width.max(1), height.max(1))
            .ok_or(LonasError::UnsupportedSurfaceFormat)?;

        config.format = format;
        config.present_mode = present_mode;
        config.alpha_mode = alpha_mode;

        Ok(Self::with_target(
            Target::Window {
                surface,
                config,
                supported_present_modes: capabilities.present_modes,
                pending_present_mode: None,
                needs_configure: true,
            },
            width,
            height,
            anti_aliasing,
        ))
    }

    pub(crate) fn new_offscreen(device: &wgpu::Device, width: u32, height: u32) -> Self {
        let format = wgpu::TextureFormat::Rgba8UnormSrgb;
        let mut state = Self::with_target(
            Target::Offscreen { texture: create_offscreen(device, width, height, format), format },
            width,
            height,
            AntiAliasing::None,
        );

        state.current_size = (width, height);
        state
    }

    fn with_target(target: Target, width: u32, height: u32, anti_aliasing: AntiAliasing) -> Self {
        Self {
            target,
            requested_size: (width, height),
            current_size: (0, 0),
            targets: None,
            anti_aliasing,
            pending_anti_aliasing: None,
            transient_msaa: false,
            history_invalidated: true,
            masks: Default::default(),
            render_scale: 1.0,
            pending_render_scale: None,
            scaled: None,
        }
    }

    pub(crate) fn size(&self) -> (u32, u32) {
        self.requested_size
    }

    pub(crate) fn format(&self) -> wgpu::TextureFormat {
        match &self.target {
            Target::Window { config, .. } => config.format,
            Target::Offscreen { format, .. } => *format,
        }
    }

    // 幅か高さが 0（最小化など）なら描かない（§9 リサイズとフレームスキップ）
    pub(crate) fn is_drawable(&self) -> bool {
        self.requested_size.0 > 0 && self.requested_size.1 > 0
    }

    pub(crate) fn resize(&mut self, width: u32, height: u32) {
        self.requested_size = (width, height);
    }

    pub(crate) fn set_present_mode(&mut self, mode: PresentMode) -> Result<(), LonasError> {
        match &mut self.target {
            Target::Window { supported_present_modes, pending_present_mode, .. } => {
                *pending_present_mode = Some(resolve_present_mode(mode, supported_present_modes)?);
            }
            Target::Offscreen { .. } => {}
        }

        Ok(())
    }

    pub(crate) fn set_anti_aliasing(&mut self, anti_aliasing: AntiAliasing) {
        self.pending_anti_aliasing = Some(anti_aliasing);
    }

    pub(crate) fn set_render_scale(&mut self, scale: f32) {
        self.pending_render_scale = Some(scale);
    }

    // 反映済みの倍率
    pub(crate) fn render_scale(&self) -> f32 {
        self.render_scale
    }

    // resize で通知された大きさに倍率を掛けた、描く絵の大きさ（画素）。0 の辺は 0 のまま（描かない）
    pub(crate) fn render_size(&self) -> (u32, u32) {
        scale_size(self.requested_size, self.render_scale)
    }

    // begin_frame で、溜まった変更を反映する。1 フレームに何度 resize されても作り直しは 1 回
    pub(crate) fn apply_pending(&mut self, device: &wgpu::Device) {
        if let Some(scale) = self.pending_render_scale.take() {
            // 描く絵の大きさが変わるため、解像度の変更と同じく TAA の履歴を無効化する
            self.history_invalidated |= scale != self.render_scale;
            self.render_scale = scale;
        }

        if let Some(anti_aliasing) = self.pending_anti_aliasing.take() {
            // 切り替えた直後は履歴がないため、無効化した状態から始める（§11 実行中の切り替え）
            self.history_invalidated |= anti_aliasing != self.anti_aliasing;
            self.anti_aliasing = anti_aliasing;
        }

        let size = self.requested_size;
        let resized = size != self.current_size;

        if resized {
            // 解像度の変更では TAA の履歴を無効化する（§11 TAA の処理の流れ）
            self.history_invalidated = true;
        }

        match &mut self.target {
            Target::Window { surface, config, pending_present_mode, needs_configure, .. } => {
                if let Some(mode) = pending_present_mode.take() {
                    config.present_mode = mode;
                    *needs_configure = true;
                }

                if (*needs_configure || resized) && self.requested_size.0 > 0 && self.requested_size.1 > 0 {
                    (config.width, config.height) = size;
                    surface.configure(device, config);
                    *needs_configure = false;
                    self.current_size = size;
                }
            }
            Target::Offscreen { texture, format } => {
                if resized && size.0 > 0 && size.1 > 0 {
                    *texture = create_offscreen(device, size.0, size.1, *format);
                    self.current_size = size;
                }
            }
        }
    }

    // 描画先を取得する。取得できない場合はそのサーフェスだけ飛ばす（§9 リサイズとフレームスキップ）
    pub(crate) fn acquire(&mut self) -> Option<Acquired> {
        if !self.is_drawable() {
            return None;
        }

        match &mut self.target {
            Target::Window { surface, needs_configure, .. } => {
                let texture = match surface.get_current_texture() {
                    wgpu::CurrentSurfaceTexture::Success(texture) => texture,
                    wgpu::CurrentSurfaceTexture::Suboptimal(texture) => {
                        *needs_configure = true;
                        texture
                    }
                    wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => return None,
                    wgpu::CurrentSurfaceTexture::Outdated => {
                        *needs_configure = true;
                        return None;
                    }
                    wgpu::CurrentSurfaceTexture::Lost => {
                        log::warn!("サーフェスが失われました。次のフレームで設定し直します");
                        *needs_configure = true;
                        return None;
                    }
                    wgpu::CurrentSurfaceTexture::Validation => {
                        log::warn!("描画先の取得で検証エラーが起きました。このフレームは描きません");
                        return None;
                    }
                };
                let view = texture.texture.create_view(&wgpu::TextureViewDescriptor::default());

                Some(Acquired { view, surface_texture: Some(texture) })
            }
            Target::Offscreen { texture, .. } => {
                Some(Acquired { view: texture.create_view(&wgpu::TextureViewDescriptor::default()), surface_texture: None })
            }
        }
    }

    // 描画先の大きさ・アンチエイリアスの方式に合わせて、深度バッファなどを用意する。作り直したら true（TAA の履歴がない）
    // 倍率が 1 でなければ、描く絵の大きさで作り、小さい絵も用意する（§11 描く解像度）
    pub(crate) fn prepare_targets(&mut self, device: &wgpu::Device, motion_format: MotionVectorFormat, draws_3d: bool, transient: bool) -> bool {
        let format = self.format();
        let size = scale_size(self.current_size, self.render_scale);

        if self.render_scale == 1.0 {
            self.scaled = None;
        } else {
            let size = (size.0.max(1), size.1.max(1));

            if !self.scaled.as_ref().is_some_and(|scaled| scaled.size == size && scaled.format == format) {
                self.scaled = Some(ScaledImage::new(device, size, format));
            }
        }

        FrameTargets::ensure(&mut self.targets, device, size, self.anti_aliasing, format, motion_format, draws_3d, transient)
    }

    // 描くための絵（深度・アンチエイリアスの描画先・小さい絵・マスクの絵）を手放す。次に描く時に prepare_targets・masks.prepare が作り直す
    // 作り直すと prepare_targets が true を返すため、TAA の履歴は使われない
    pub(crate) fn release_targets(&mut self) {
        self.targets = None;
        self.scaled = None;
        self.masks.release_textures();
    }

    #[cfg(test)]
    pub(crate) fn has_targets(&self) -> bool {
        self.targets.is_some() || self.scaled.is_some() || self.masks.textures().is_some()
    }

    // テストで、MSAA の絵の使い方
    #[cfg(test)]
    pub(crate) fn msaa_usages(&self) -> Option<wgpu::TextureUsages> {
        self.targets.as_ref().and_then(FrameTargets::msaa_usages)
    }

    // テストで、小さい絵の大きさ（倍率が 1 なら None）
    #[cfg(test)]
    pub(crate) fn scaled_size(&self) -> Option<(u32, u32)> {
        self.scaled.as_ref().map(|scaled| scaled.size)
    }

    // 小さい絵（倍率が 1 なら None）
    pub(crate) fn scaled_view(&self) -> Option<&wgpu::TextureView> {
        self.scaled.as_ref().map(|scaled| &scaled.view)
    }

    // DrawManager* と後処理が描く先。倍率が 1 ならサーフェスそのもの、そうでなければ小さい絵（prepare_targets の後に呼ぶ）
    pub(crate) fn targets_and_view<'a>(&'a mut self, acquired: &'a Acquired) -> (&'a mut FrameTargets, &'a wgpu::TextureView) {
        let view = self.scaled.as_ref().map_or(&acquired.view, |scaled| &scaled.view);

        (self.targets.as_mut().expect("prepare_targets を先に呼ぶこと"), view)
    }

    // 描いた画像を RGBA の行の並びとして読み戻す（ウィンドウのない描き先だけ。GPU の処理が終わるまで待つ）
    pub(crate) fn read_pixels(&self, device: &wgpu::Device, queue: &wgpu::Queue) -> Vec<[u8; 4]> {
        let Target::Offscreen { texture, .. } = &self.target else { panic!("ウィンドウのサーフェスは読み戻せません") };
        let (width, height) = (texture.width(), texture.height());
        let row_bytes = (width * 4).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Lonas readback"),
            size: (row_bytes * height) as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&Default::default());

        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row_bytes), rows_per_image: None },
            },
            texture.size(),
        );
        queue.submit([encoder.finish()]);
        buffer.map_async(wgpu::MapMode::Read, .., |result| result.unwrap());
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();

        let data = buffer.get_mapped_range(..).unwrap();
        (0..height)
            .flat_map(|y| {
                let row = &data[(y * row_bytes) as usize..];
                (0..width as usize).map(move |x| [row[x * 4], row[x * 4 + 1], row[x * 4 + 2], row[x * 4 + 3]])
            })
            .collect()
    }
}

impl ScaledImage {
    fn new(device: &wgpu::Device, size: (u32, u32), format: wgpu::TextureFormat) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Lonas scaled"),
            size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            // 描いて、引き伸ばす時に読む
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());

        Self { size, format, _texture: texture, view }
    }
}

// 大きさに倍率を掛ける。四捨五入し、0 でない辺は 1 画素以上にする
pub(crate) fn scale_size(size: (u32, u32), scale: f32) -> (u32, u32) {
    if scale == 1.0 {
        return size;
    }

    let scale_side = |side: u32| if side == 0 { 0 } else { ((side as f32 * scale).round() as u32).max(1) };

    (scale_side(size.0), scale_side(size.1))
}

fn create_offscreen(device: &wgpu::Device, width: u32, height: u32, format: wgpu::TextureFormat) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Lonas offscreen"),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    })
}

// Lonas の PresentMode を wgpu のものにする。Auto* は wgpu が使えるものを選ぶため必ず成功する（§8）
fn resolve_present_mode(mode: PresentMode, supported: &[wgpu::PresentMode]) -> Result<wgpu::PresentMode, LonasError> {
    let resolved = match mode {
        PresentMode::AutoVsync => return Ok(wgpu::PresentMode::AutoVsync),
        PresentMode::AutoNoVsync => return Ok(wgpu::PresentMode::AutoNoVsync),
        PresentMode::Fifo => wgpu::PresentMode::Fifo,
        PresentMode::FifoRelaxed => wgpu::PresentMode::FifoRelaxed,
        PresentMode::Mailbox => wgpu::PresentMode::Mailbox,
        PresentMode::Immediate => wgpu::PresentMode::Immediate,
    };

    // Fifo はすべての環境で使える
    if resolved == wgpu::PresentMode::Fifo || supported.contains(&resolved) {
        Ok(resolved)
    } else {
        Err(LonasError::UnsupportedPresentMode(mode))
    }
}

// 頼まれた重ね方を、サーフェスが対応しているものから選ぶ（§8 サーフェスの重ね方）
fn resolve_alpha_mode(mode: AlphaMode, supported: &[wgpu::CompositeAlphaMode]) -> Result<wgpu::CompositeAlphaMode, LonasError> {
    let candidates: &[wgpu::CompositeAlphaMode] = match mode {
        AlphaMode::Opaque => return Ok(wgpu::CompositeAlphaMode::Opaque),
        AlphaMode::Transparent => &[wgpu::CompositeAlphaMode::PreMultiplied, wgpu::CompositeAlphaMode::PostMultiplied],
        AlphaMode::PreMultiplied => &[wgpu::CompositeAlphaMode::PreMultiplied],
        AlphaMode::PostMultiplied => &[wgpu::CompositeAlphaMode::PostMultiplied],
    };

    candidates
        .iter()
        .copied()
        .find(|candidate| supported.contains(candidate))
        .ok_or(LonasError::UnsupportedAlphaMode(mode))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_size_rounds_and_keeps_zero() {
        assert_eq!(scale_size((1920, 1080), 1.0), (1920, 1080));
        assert_eq!(scale_size((1920, 1080), 0.75), (1440, 810));
        assert_eq!(scale_size((1921, 1081), 0.5), (961, 541));
        assert_eq!(scale_size((1, 0), 0.5), (1, 0));
    }

    #[test]
    fn opaque_always_resolves() {
        assert_eq!(resolve_alpha_mode(AlphaMode::Opaque, &[]).unwrap(), wgpu::CompositeAlphaMode::Opaque);
    }

    #[test]
    fn transparent_prefers_pre_multiplied() {
        let both = [wgpu::CompositeAlphaMode::PostMultiplied, wgpu::CompositeAlphaMode::PreMultiplied];
        let post_only = [wgpu::CompositeAlphaMode::Opaque, wgpu::CompositeAlphaMode::PostMultiplied];

        assert_eq!(resolve_alpha_mode(AlphaMode::Transparent, &both).unwrap(), wgpu::CompositeAlphaMode::PreMultiplied);
        assert_eq!(resolve_alpha_mode(AlphaMode::Transparent, &post_only).unwrap(), wgpu::CompositeAlphaMode::PostMultiplied);
    }

    #[test]
    fn unsupported_alpha_mode_is_error() {
        let opaque_only = [wgpu::CompositeAlphaMode::Opaque];

        assert!(matches!(
            resolve_alpha_mode(AlphaMode::Transparent, &opaque_only),
            Err(LonasError::UnsupportedAlphaMode(AlphaMode::Transparent))
        ));
        assert!(matches!(
            resolve_alpha_mode(AlphaMode::PreMultiplied, &opaque_only),
            Err(LonasError::UnsupportedAlphaMode(AlphaMode::PreMultiplied))
        ));
    }

    #[test]
    fn auto_modes_always_resolve() {
        assert_eq!(resolve_present_mode(PresentMode::AutoVsync, &[]).unwrap(), wgpu::PresentMode::AutoVsync);
        assert_eq!(resolve_present_mode(PresentMode::AutoNoVsync, &[]).unwrap(), wgpu::PresentMode::AutoNoVsync);
        assert_eq!(resolve_present_mode(PresentMode::Fifo, &[]).unwrap(), wgpu::PresentMode::Fifo);
    }

    #[test]
    fn unsupported_manual_mode_is_error() {
        let supported = [wgpu::PresentMode::Fifo, wgpu::PresentMode::Mailbox];

        assert_eq!(resolve_present_mode(PresentMode::Mailbox, &supported).unwrap(), wgpu::PresentMode::Mailbox);
        assert!(matches!(
            resolve_present_mode(PresentMode::Immediate, &supported),
            Err(LonasError::UnsupportedPresentMode(PresentMode::Immediate)),
        ));
    }
}
