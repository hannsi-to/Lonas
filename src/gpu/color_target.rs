// 画面の外の色の絵（§10 色の絵）。Object2D::target で描き先に選び、Object2D::bind_texture でテクスチャとして読む
// Aevon の 04d の 16〜19（Wallpaper Engine の効果のパス）

use crate::color::Color;
use crate::draw::DrawView;
use crate::slots::SlotId;

// 色の絵の形式。サーフェスと同じく sRGB で持つ（シェーダーは線形の値を書き、読む時も線形に戻る）
pub(crate) const COLOR_TARGET_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;

// 色の絵の幅・高さの上限（画素）。アダプターの上限が小さければそちら
pub const MAX_COLOR_TARGET_SIZE: u32 = 4096;

// GpuContext::create_color_target が返す。発行元の GpuContext・番号・世代を持つ（SurfaceId と同じ、§11 ID）
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct ColorTargetId(pub(crate) SlotId);

// end_frame_with_color_targets で色の絵に描くもの。渡した順に描く（パス 1 → パス 2 → … → サーフェス）
// views の DrawManager* の Object* のうち、target(Some(この色の絵)) の物だけを描く
pub struct ColorTargetDraw<'a> {
    pub target: ColorTargetId,
    // 描く前にこの色で消す。None なら前の中身を残して重ねる
    pub clear_color: Option<Color>,
    pub views: &'a [DrawView],
}

pub(crate) struct ColorTargetEntry {
    pub size: (u32, u32),
    // MSAA の数（1 ならアンチエイリアスなし）
    pub samples: u32,
    pub texture: wgpu::Texture,
    // 読む時の画像の全体。samples が 1 なら描く所も同じ
    pub view: wgpu::TextureView,
    // samples が 2 以上の時の描く所（MSAA の絵）。描くパスの終わりに view へまとめる（resolve）
    pub multisampled: Option<(wgpu::Texture, wgpu::TextureView)>,
    // Object2D::backdrop の写し（§10 ここまで描いた物の写し）。初めて要る時に作る
    pub backdrop: Option<(wgpu::Texture, wgpu::TextureView)>,
}

impl ColorTargetEntry {
    pub(crate) fn new(device: &wgpu::Device, width: u32, height: u32, samples: u32) -> Self {
        // 作った時はすべて 0（透明な黒）
        let texture = create(
            device,
            "Lonas color target",
            width,
            height,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
        );
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let multisampled = multisampled(device, width, height, samples);

        Self { size: (width, height), samples, texture, view, multisampled, backdrop: None }
    }

    // ほかの色の絵と同じテクスチャを使う（GpuContext::share_color_target）
    pub(crate) fn share(&mut self, (texture, view): (wgpu::Texture, wgpu::TextureView)) {
        (self.texture, self.view) = (texture, view);
    }

    // 自分だけのテクスチャを作り直す（GpuContext::unshare_color_target）。中身は透明な黒から
    pub(crate) fn unshare(&mut self, device: &wgpu::Device) {
        let (width, height) = self.size;
        let fresh = Self::new(device, width, height, 1);
        (self.texture, self.view) = (fresh.texture, fresh.view);
    }

    // MSAA の数を替える。MSAA の絵は作り直すので、前の中身は残らない（次に描く時は透明な黒から）。読む所の絵はそのまま
    pub(crate) fn set_samples(&mut self, device: &wgpu::Device, samples: u32) {
        if samples != self.samples {
            let (width, height) = self.size;
            self.samples = samples;
            self.multisampled = multisampled(device, width, height, samples);
        }
    }

    // 描く所（MSAA の絵）と、まとめる先（MSAA の時だけ）
    pub(crate) fn attachment(&self) -> (&wgpu::TextureView, Option<&wgpu::TextureView>) {
        match &self.multisampled {
            Some((_, multisampled)) => (multisampled, Some(&self.view)),
            None => (&self.view, None),
        }
    }

    pub(crate) fn ensure_backdrop(&mut self, device: &wgpu::Device) {
        if self.backdrop.is_none() {
            let (width, height) = self.size;
            let texture = create(
                device,
                "Lonas backdrop",
                width,
                height,
                wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            );
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());

            self.backdrop = Some((texture, view));
        }
    }

    // ここまで描いた中身を写しへコピーする（描画のパスの外で呼ぶ）
    pub(crate) fn copy_to_backdrop(&self, encoder: &mut wgpu::CommandEncoder) {
        let (backdrop, _) = self.backdrop.as_ref().expect("ensure_backdrop を先に呼ぶこと");

        encoder.copy_texture_to_texture(self.texture.as_image_copy(), backdrop.as_image_copy(), self.texture.size());
    }
}

fn multisampled(device: &wgpu::Device, width: u32, height: u32, samples: u32) -> Option<(wgpu::Texture, wgpu::TextureView)> {
    (samples > 1).then(|| {
        let texture = create_with_samples(device, "Lonas color target (MSAA)", width, height, samples, wgpu::TextureUsages::RENDER_ATTACHMENT);
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());

        (texture, view)
    })
}

fn create(device: &wgpu::Device, label: &str, width: u32, height: u32, usage: wgpu::TextureUsages) -> wgpu::Texture {
    create_with_samples(device, label, width, height, 1, usage)
}

fn create_with_samples(device: &wgpu::Device, label: &str, width: u32, height: u32, samples: u32, usage: wgpu::TextureUsages) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: samples,
        dimension: wgpu::TextureDimension::D2,
        format: COLOR_TARGET_FORMAT,
        usage,
        view_formats: &[],
    })
}

// テストで、色の絵を RGBA の行の並びとして読み戻す
#[cfg(test)]
pub(crate) fn read_texture(device: &wgpu::Device, queue: &wgpu::Queue, texture: &wgpu::Texture) -> Vec<[u8; 4]> {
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
