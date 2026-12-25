// マスク（§10 切り取り）。サーフェスの描く絵と同じ大きさ（§11 描く解像度の倍率を掛けた大きさ）の画像に、普通の物より先に描き、その濃さで切り取る（描く物のアルファを赤に入れる）

use crate::draw::DrawView;
use crate::slots::SlotId;

// 描画先の形式。赤だけを持ち、描く物のアルファ（濃さ）を入れる（1 画素 1 バイト）
pub(crate) const MASK_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R8Unorm;

// GpuContext::create_mask_target が返す。発行元の GpuContext・番号・世代を持つ（SurfaceId と同じ、§11 ID）
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct MaskTargetId(pub(crate) SlotId);

// end_frame でマスクに描くもの（SurfaceDraw::masks）。views の DrawManager* の Object* を、target のマスクに描く
// views の DrawManager* の実体は、SurfaceDraw::views と同じく end_frame の draw_managers に渡す
pub struct MaskDraw<'a> {
    pub target: MaskTargetId,
    pub views: &'a [DrawView],
}

// GpuContext が持つマスクの記録
pub(crate) struct MaskEntry {
    pub surface: crate::gpu::SurfaceId,
}

// サーフェスのマスクの画像。レイヤーごとに 1 つのマスク。大きさ・数・MSAA が変わったら end_frame で作り直す（中身は毎フレーム描き直すため）
#[derive(Default)]
pub(crate) struct SurfaceMasks {
    // マスク → サーフェスのマスクの画像（配列）の中のレイヤー
    layers: std::collections::HashMap<MaskTargetId, u32>,
    // レイヤーごとに使っているか
    used: Vec<bool>,
    textures: Option<MaskTextures>,
}

pub(crate) struct MaskTextures {
    size: (u32, u32),
    layers: u32,
    sample_count: u32,
    // MSAA の画像を、描画のパスの間だけ持つか（§11 MSAA の絵をパスの間だけ持つ）
    pub transient: bool,
    #[cfg_attr(not(test), allow(dead_code))]
    texture: wgpu::Texture,
    // シェーダーが読む配列
    pub array_view: wgpu::TextureView,
    // レイヤーごとの描画先
    pub layer_views: Vec<wgpu::TextureView>,
    // MSAA の時に描く画像。レイヤーへ解決する
    pub multisampled: Option<wgpu::TextureView>,
}

impl SurfaceMasks {
    // 空いているレイヤーを割り当てる
    pub(crate) fn add(&mut self, id: MaskTargetId) {
        let layer = match self.used.iter().position(|used| !used) {
            Some(layer) => {
                self.used[layer] = true;
                layer as u32
            }
            None => {
                self.used.push(true);
                self.used.len() as u32 - 1
            }
        };

        self.layers.insert(id, layer);
    }

    pub(crate) fn remove(&mut self, id: MaskTargetId) {
        let layer = self.layers.remove(&id).expect("サーフェスにないマスクです");
        self.used[layer as usize] = false;

        while self.used.last() == Some(&false) {
            self.used.pop();
        }
    }

    pub(crate) fn layers(&self) -> &std::collections::HashMap<MaskTargetId, u32> {
        &self.layers
    }

    pub(crate) fn ids(&self) -> Vec<MaskTargetId> {
        self.layers.keys().copied().collect()
    }

    // 画像を用意する。マスクがなければ捨てる
    pub(crate) fn prepare(&mut self, device: &wgpu::Device, size: (u32, u32), sample_count: u32, transient: bool) -> Option<&MaskTextures> {
        if self.used.is_empty() {
            self.textures = None;
            return None;
        }

        let size = (size.0.max(1), size.1.max(1));
        let layers = self.used.len() as u32;
        let current = self.textures.as_ref().map(|t| (t.size, t.layers, t.sample_count, t.transient));

        if current != Some((size, layers, sample_count, transient)) {
            self.textures = Some(MaskTextures::new(device, size, layers, sample_count, transient));
        }

        self.textures.as_ref()
    }

    // 画像を手放す。マスクの割り当て（レイヤー）は残し、次の prepare で作り直す（中身は毎フレーム描き直す）
    pub(crate) fn release_textures(&mut self) {
        self.textures = None;
    }

    pub(crate) fn textures(&self) -> Option<&MaskTextures> {
        self.textures.as_ref()
    }
}

impl MaskTextures {
    fn new(device: &wgpu::Device, size: (u32, u32), layers: u32, sample_count: u32, transient: bool) -> Self {
        let extent = wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: layers };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Lonas masks"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: MASK_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let array_view = texture.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        });
        let layer_views = (0..layers)
            .map(|layer| {
                texture.create_view(&wgpu::TextureViewDescriptor {
                    dimension: Some(wgpu::TextureViewDimension::D2),
                    base_array_layer: layer,
                    array_layer_count: Some(1),
                    ..Default::default()
                })
            })
            .collect();
        let multisampled = (sample_count > 1).then(|| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some("Lonas mask multisampled"),
                    size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count,
                    dimension: wgpu::TextureDimension::D2,
                    format: MASK_FORMAT,
                    usage: crate::render::antialiasing::msaa_usage(transient),
                    view_formats: &[],
                })
                .create_view(&Default::default())
        });

        Self { size, layers, sample_count, transient, texture, array_view, layer_views, multisampled }
    }

    #[cfg(test)]
    pub(crate) fn texture(&self) -> &wgpu::Texture {
        &self.texture
    }
}

// マスクを使わない時にシェーダーに置く、透明な 1 画素
pub(crate) fn empty_masks(device: &wgpu::Device) -> wgpu::TextureView {
    device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("Lonas empty masks"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: MASK_FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        })
        .create_view(&wgpu::TextureViewDescriptor { dimension: Some(wgpu::TextureViewDimension::D2Array), ..Default::default() })
}
