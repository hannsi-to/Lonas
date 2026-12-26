// GPU 上のテクスチャアトラス（§11 TextureAtlas）
// 配置は登録の時に ResourceManager が決める（満ちたら Err にするため）。画像の転送・ミップマップ・レイヤーの追加・texture_rects の表はここで行う
// GPU の命令（ミップマップ・BGRA と外の絵の写し）は、そのフレームの encoder にまとめて記録する（Uploads、§11 ミップマップ）

use std::collections::HashMap;

use bytemuck::{Pod, Zeroable};

use super::packer::{Placement, ShelfPacker};
use crate::config::{FilterMode, LonasConfig};
use crate::resource::{CompressedData, TextureContents, TextureData};
use wgpu::util::DeviceExt;

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;
// テクスチャ未指定を表す色（ピンク紫、§11 texture() を呼ばなかった Object*）
const MISSING: [u8; 4] = [255, 0, 255, 255];

// WGSL の TextureRect（32 バイト、§11 シェーダーとの約束事）
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Pod, Zeroable)]
struct GpuTextureRect {
    rect: [f32; 4],
    layer: u32,
    _pad: [u32; 3],
}

const _: () = assert!(size_of::<GpuTextureRect>() == crate::wgsl::TEXTURE_RECT_SIZE as usize);

// 1 枚ずつ置くテクスチャ。アトラスと同じ形式で、レイヤーが 1 枚だけのもの
struct SeparateTexture {
    texture: wgpu::Texture,
    // シェーダーのアトラスの場所に置く画像（texture_2d_array）
    array: wgpu::TextureView,
    // bind_texture 用の画像（texture_2d）
    single: wgpu::TextureView,
}

// テクスチャの反映で GPU に送る命令の記録先（§11 ミップマップ）。end_frame ではそのフレームの encoder を使い、submit を増やさない
// queue.write_texture で書いた画素は、次の submit の命令より先に GPU に届く。そのため、書く → 命令（ミップマップ・写し）の順は 1 つの encoder でも守られる
// 逆の順（命令 → 書く）が要るのはレイヤーを増やす時（古い絵からのコピー → 新しい絵へ書く）だけで、その時は flush で先に送る
pub(crate) struct Uploads<'a> {
    pub device: &'a wgpu::Device,
    pub queue: &'a wgpu::Queue,
    pub encoder: &'a mut wgpu::CommandEncoder,
}

impl Uploads<'_> {
    // ここまでに記録した命令を送り、新しい encoder に替える
    fn flush(&mut self) {
        let encoder = std::mem::replace(self.encoder, self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("Lonas frame") }));

        self.queue.submit([encoder.finish()]);
    }
}

pub(crate) struct Atlas {
    // 今のレイヤー数と上限
    layers: u32,
    max_layers: u32,
    size: u32,
    mip_level_count: u32,
    growth_factor: f32,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    // レイヤーごとの画像（bind_texture 用）。初めて要る時に作る
    layer_views: HashMap<u32, wgpu::TextureView>,
    sampler: wgpu::Sampler,
    // テクスチャの番号 → アトラス上の範囲とレイヤー（§11 UV の変換）
    rects: wgpu::Buffer,
    placements: HashMap<u32, Placement>,
    // アトラスに詰めず 1 枚ずつ置くテクスチャの画像（§11 1 枚ずつ置くテクスチャ）
    separate: HashMap<u32, SeparateTexture>,
    // BGRA・外の絵の写し元（§11 外の GPU の絵）。BGRA は転送先として使い回し、外の絵は次に替えるか解除するまで持つ
    sources: HashMap<u32, wgpu::Texture>,
    mipmap: MipmapGenerator,
    blit: Blit,
}

impl Atlas {
    pub(crate) fn new(device: &wgpu::Device, queue: &wgpu::Queue, config: &LonasConfig) -> Self {
        let atlas = &config.texture_atlas;
        let filter = match atlas.filter {
            FilterMode::Nearest => wgpu::FilterMode::Nearest,
            FilterMode::Linear => wgpu::FilterMode::Linear,
        };
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("Lonas atlas"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: filter,
            min_filter: filter,
            mipmap_filter: if atlas.mip_level_count > 1 { wgpu::MipmapFilterMode::Linear } else { wgpu::MipmapFilterMode::Nearest },
            ..Default::default()
        });
        let texture = create_texture(device, (atlas.size, atlas.size), atlas.initial_layers, atlas.mip_level_count);
        let (_, missing) = ShelfPacker::for_texture_atlas(atlas);
        let mut result = Self {
            layers: atlas.initial_layers,
            max_layers: atlas.max_layers,
            size: atlas.size,
            mip_level_count: atlas.mip_level_count,
            growth_factor: config.dynamic_growth_factor,
            view: array_view(&texture),
            layer_views: HashMap::new(),
            texture,
            sampler,
            rects: create_rects(device, 64),
            placements: HashMap::new(),
            separate: HashMap::new(),
            sources: HashMap::new(),
            mipmap: MipmapGenerator::new(device),
            blit: Blit::new(device),
        };

        // 番号 0 はテクスチャ未指定のピンク紫の 1 画素
        let mut encoder = device.create_command_encoder(&Default::default());
        result.add(&mut Uploads { device, queue, encoder: &mut encoder }, 0, missing, TextureData::from_rgba(1, 1, MISSING.to_vec()));
        queue.submit([encoder.finish()]);

        result
    }

    pub(crate) fn view(&self) -> &wgpu::TextureView {
        &self.view
    }

    pub(crate) fn sampler(&self) -> &wgpu::Sampler {
        &self.sampler
    }

    pub(crate) fn rects(&self) -> &wgpu::Buffer {
        &self.rects
    }

    // 登録の時に決めた場所へ、余白を付けて転送し、ミップマップを作る（end_frame の「2. リソースの反映」）
    // 場所のレイヤーがまだなければ増やす。命令は uploads の encoder に記録し、テクスチャごとには送らない
    pub(crate) fn add(&mut self, uploads: &mut Uploads<'_>, slot: u32, placement: Placement, data: TextureData) {
        assert_eq!((placement.width, placement.height), (data.width, data.height), "テクスチャの中身の大きさが配置と違います");

        if let TextureContents::Compressed(image) = data.contents {
            self.sources.remove(&slot);
            self.separate.insert(slot, compressed(uploads.device, uploads.queue, &image));
            self.placements.insert(slot, placement);
            self.write_rect(uploads.device, uploads.queue, slot);
            return;
        }

        if placement.separate {
            let texture = create_texture(uploads.device, (placement.outer_width, placement.outer_height), 1, self.levels(&placement));
            let (array, single) = (array_view(&texture), layer_view(&texture, 0));
            self.separate.insert(slot, SeparateTexture { texture, array, single });
        } else if placement.layer >= self.layers {
            self.add_layers(uploads, placement.layer + 1);
        }

        self.upload(uploads, slot, &placement, data);
        self.placements.insert(slot, placement);
        self.write_rect(uploads.device, uploads.queue, slot);
    }

    // 同じ大きさの新しい中身を、同じ場所に書き直す（update_texture_*）。配置と texture_rects の表は変わらない
    pub(crate) fn update(&mut self, uploads: &mut Uploads<'_>, slot: u32, data: TextureData) {
        let placement = *self.placements.get(&slot).expect("アトラスに置いていないテクスチャの中身を替えようとしました");

        assert_eq!((placement.width, placement.height), (data.width, data.height), "テクスチャの中身の大きさが配置と違います");
        self.upload(uploads, slot, &placement, data);
    }

    // 余白を付けて置き、ミップマップを作る（段数が 1 なら作らない）
    // RGBA はそのまま転送する。BGRA と外の絵は GPU の描画で並びを直して写す（CPU で並べ替えない、§11 外の GPU の絵）
    fn upload(&mut self, uploads: &mut Uploads<'_>, slot: u32, placement: &Placement, data: TextureData) {
        let (device, queue) = (uploads.device, uploads.queue);
        let encoder = &mut *uploads.encoder;
        let target = self.separate.get(&slot).map_or(&self.texture, |separate| &separate.texture).clone();

        match data.contents {
            TextureContents::Rgba(pixels) => {
                let padded = pad_with_edges(&pixels, data.width, data.height, placement);
                self.sources.remove(&slot);

                queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &target,
                        mip_level: 0,
                        origin: wgpu::Origin3d { x: placement.outer_x, y: placement.outer_y, z: placement.layer },
                        aspect: wgpu::TextureAspect::All,
                    },
                    &padded,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(placement.outer_width * 4),
                        rows_per_image: Some(placement.outer_height),
                    },
                    wgpu::Extent3d { width: placement.outer_width, height: placement.outer_height, depth_or_array_layers: 1 },
                );
            }
            TextureContents::Bgra(pixels) => {
                let source = self.bgra_source(device, slot, data.width, data.height);

                // write_texture は、この後に送る encoder より先に GPU に届く
                queue.write_texture(
                    source.as_image_copy(),
                    &pixels,
                    wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(data.width * 4), rows_per_image: Some(data.height) },
                    wgpu::Extent3d { width: data.width, height: data.height, depth_or_array_layers: 1 },
                );
                self.blit.copy(device, encoder, &target, &source, placement);
            }
            // 登録の時は add が置き、中身を替えることはできない（update_* が Err にする）
            TextureContents::Compressed(_) => unreachable!("圧縮したテクスチャの中身は替えられません"),
            TextureContents::External(frame) => {
                self.blit.copy(device, encoder, &target, frame.texture(), placement);
                frame.release(encoder);
                // 次に替えるか解除するまで持つ（使う側との約束）
                self.sources.insert(slot, frame.texture().clone());
            }
        }

        for level in 1..self.levels(placement) {
            self.mipmap.generate(device, encoder, &target, placement, level);
        }
    }

    // そのテクスチャの画像の段数。ミップマップを作らないテクスチャ（1 枚ずつ置くものだけ）は 1 段（§11 ミップマップを作らないテクスチャ）
    fn levels(&self, placement: &Placement) -> u32 {
        if placement.separate && !placement.mipmaps { 1 } else { self.mip_level_count }
    }

    // BGRA を転送する Bgra8Unorm のテクスチャ。同じ大きさの前のものがあれば使い回す
    fn bgra_source(&mut self, device: &wgpu::Device, slot: u32, width: u32, height: u32) -> wgpu::Texture {
        if let Some(source) = self.sources.get(&slot)
            && source.usage().contains(wgpu::TextureUsages::COPY_DST)
            && (source.width(), source.height()) == (width, height)
        {
            return source.clone();
        }

        let source = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Lonas BGRA source"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        self.sources.insert(slot, source.clone());

        source
    }

    // 場所の空きは ResourceManager が戻す。表の値は番号が再利用されるまで残す（§11 UV の変換）
    pub(crate) fn remove(&mut self, slot: u32) {
        self.placements.remove(&slot);
        self.separate.remove(&slot);
        self.sources.remove(&slot);
    }

    #[cfg(test)]
    pub(crate) fn layer_count(&self) -> u32 {
        self.layers
    }

    pub(crate) fn placement(&self, slot: u32) -> Option<Placement> {
        self.placements.get(&slot).copied()
    }

    // 写し元として持っているテクスチャ（BGRA の転送先・外の絵）
    #[cfg(test)]
    pub(crate) fn source(&self, slot: u32) -> Option<&wgpu::Texture> {
        self.sources.get(&slot)
    }

    // 番号のテクスチャが載っている画像の幅・高さ
    fn sheet_size(&self, slot: u32) -> [f32; 2] {
        match self.separate.get(&slot) {
            Some(separate) => [separate.texture.width() as f32, separate.texture.height() as f32],
            None => [self.size as f32; 2],
        }
    }

    // bind_texture で読む時の、番号のテクスチャの画像と、余白を含まない範囲の UV
    pub(crate) fn bound(&mut self, slot: u32) -> Option<(wgpu::TextureView, [f32; 4])> {
        let placement = self.placement(slot)?;
        let rect = self.rect(slot).rect;
        let view = match self.separate.get(&slot) {
            Some(separate) => separate.single.clone(),
            None => self.layer_view(placement.layer),
        };

        Some((view, rect))
    }

    // 1 枚ずつ置いたテクスチャの、シェーダーのアトラスの場所に置く画像。アトラスに詰めたものは None
    // テスト用：1 枚ずつ置いたテクスチャの画像の段数
    #[cfg(test)]
    pub(crate) fn separate_levels(&self, slot: u32) -> Option<u32> {
        self.separate.get(&slot).map(|separate| separate.texture.mip_level_count())
    }

    pub(crate) fn separate_view(&self, slot: u32) -> Option<&wgpu::TextureView> {
        self.separate.get(&slot).map(|separate| &separate.array)
    }

    pub(crate) fn mip_level_count(&self) -> u32 {
        self.mip_level_count
    }

    // 1 つのレイヤーだけの画像（bind_texture で読む、§10 何枚かのテクスチャ）。アトラスを作り直すまで同じ物を返す
    fn layer_view(&mut self, layer: u32) -> wgpu::TextureView {
        let texture = &self.texture;

        self.layer_views
            .entry(layer)
            .or_insert_with(|| layer_view(texture, layer))
            .clone()
    }

    #[cfg(test)]
    pub(crate) fn texture(&self) -> &wgpu::Texture {
        &self.texture
    }

    fn write_rect(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, slot: u32) {
        let needed = (slot as u64 + 1) * size_of::<GpuTextureRect>() as u64;

        if needed > self.rects.size() {
            // 表を大きくするときは、すべての番号を書き直す
            let entries = (slot as u64 + 1).next_power_of_two();
            self.rects = create_rects(device, entries);

            for &slot in self.placements.keys() {
                queue.write_buffer(&self.rects, slot as u64 * size_of::<GpuTextureRect>() as u64, bytemuck::bytes_of(&self.rect(slot)));
            }
        }

        queue.write_buffer(&self.rects, slot as u64 * size_of::<GpuTextureRect>() as u64, bytemuck::bytes_of(&self.rect(slot)));
    }

    // 余白を含まない範囲の UV（§11 にじみ対策）
    fn rect(&self, slot: u32) -> GpuTextureRect {
        let p = &self.placements[&slot];
        let [width, height] = self.sheet_size(slot);

        GpuTextureRect {
            rect: [p.inner_x as f32 / width, p.inner_y as f32 / height, p.width as f32 / width, p.height as f32 / height],
            layer: p.layer,
            _pad: [0; 3],
        }
    }

    // needed 枚以上、max_layers まで増やす。より多いレイヤーのテクスチャを作り、既存の内容をコピーして差し替える（§11 容量を超えた場合）
    // ResourceManager が max_layers を超える場所を渡すことはない
    fn add_layers(&mut self, uploads: &mut Uploads<'_>, needed: u32) {
        let device = uploads.device;
        let current = self.layers;

        assert!(needed <= self.max_layers, "テクスチャアトラスのレイヤー数が max_layers（{}）を超えます", self.max_layers);
        self.layers = ((current as f32 * self.growth_factor).ceil() as u32).max(needed).min(self.max_layers);

        let texture = create_texture(device, (self.size, self.size), self.layers, self.mip_level_count);
        // このフレームにここまで記録した命令（古い絵のミップマップなど）の後に、コピーを記録する
        for level in 0..self.mip_level_count {
            let size = (self.size >> level).max(1);
            uploads.encoder.copy_texture_to_texture(
                wgpu::TexelCopyTextureInfo { texture: &self.texture, mip_level: level, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                wgpu::TexelCopyTextureInfo { texture: &texture, mip_level: level, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                wgpu::Extent3d { width: size, height: size, depth_or_array_layers: current },
            );
        }

        // 新しいテクスチャへの書き込み（write_texture）より先にコピーを終えるため、ここで送る
        // （write_texture は次の submit の命令より先に届くので、送らずに続けると、コピーが新しい中身を古い中身で上書きする）
        uploads.flush();
        self.view = array_view(&texture);
        self.texture = texture;
        self.layer_views.clear();
    }
}

// 余白を、テクスチャの端の画素を複製して埋める（端で ClampToEdge と同じ見た目になる、§11 にじみ対策）
fn pad_with_edges(pixels: &[u8], width: u32, height: u32, placement: &Placement) -> Vec<u8> {
    let (left, top) = (placement.inner_x - placement.outer_x, placement.inner_y - placement.outer_y);
    let mut padded = Vec::with_capacity((placement.outer_width * placement.outer_height * 4) as usize);

    for y in 0..placement.outer_height {
        let source_y = (y as i64 - top as i64).clamp(0, height as i64 - 1) as u32;

        for x in 0..placement.outer_width {
            let source_x = (x as i64 - left as i64).clamp(0, width as i64 - 1) as u32;
            let index = ((source_y * width + source_x) * 4) as usize;
            padded.extend_from_slice(&pixels[index..index + 4]);
        }
    }

    padded
}

fn create_texture(device: &wgpu::Device, (width, height): (u32, u32), layers: u32, mip_level_count: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Lonas atlas"),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: layers },
        mip_level_count,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMAT,
        // ミップマップを描画で作るため RENDER_ATTACHMENT、レイヤーを増やすときのコピーのため COPY_SRC
        usage: wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    })
}

// 圧縮した絵を、渡された段ごと、そのまま置く（§11 圧縮したままのテクスチャ）。描画で書けない形式なので、余白とミップマップは作らない
fn compressed(device: &wgpu::Device, queue: &wgpu::Queue, image: &CompressedData) -> SeparateTexture {
    assert!(
        device.features().contains(wgpu::Features::TEXTURE_COMPRESSION_BC),
        "この GPU は圧縮したテクスチャを置けません。GpuContext::supports_compressed_textures を確かめてください",
    );

    let (width, height) = image.sheet;
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Lonas compressed texture"),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: image.levels.len() as u32,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: image.format.wgpu(),
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });

    for (level, bytes) in image.levels.iter().enumerate() {
        // 小さい段でも、送るのは箱の単位
        let (columns, rows) = ((width >> level).max(1).div_ceil(4), (height >> level).max(1).div_ceil(4));

        queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &texture, mip_level: level as u32, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            bytes,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(columns * image.format.block_bytes()), rows_per_image: Some(rows) },
            wgpu::Extent3d { width: columns * 4, height: rows * 4, depth_or_array_layers: 1 },
        );
    }

    let (array, single) = (array_view(&texture), layer_view(&texture, 0));

    SeparateTexture { texture, array, single }
}

fn array_view(texture: &wgpu::Texture) -> wgpu::TextureView {
    texture.create_view(&wgpu::TextureViewDescriptor { dimension: Some(wgpu::TextureViewDimension::D2Array), ..Default::default() })
}

fn layer_view(texture: &wgpu::Texture, layer: u32) -> wgpu::TextureView {
    texture.create_view(&wgpu::TextureViewDescriptor {
        label: Some("Lonas atlas layer"),
        dimension: Some(wgpu::TextureViewDimension::D2),
        base_array_layer: layer,
        array_layer_count: Some(1),
        ..Default::default()
    })
}

fn create_rects(device: &wgpu::Device, entries: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Lonas texture rects"),
        size: entries * size_of::<GpuTextureRect>() as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

struct MipmapGenerator {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
}

impl MipmapGenerator {
    fn new(device: &wgpu::Device) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Lonas mipmap"),
            source: wgpu::ShaderSource::Wgsl(include_str!("mipmap.wgsl").into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Lonas mipmap"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Lonas mipmap"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Lonas mipmap"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(FORMAT.into())],
            }),
            multiview_mask: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("Lonas mipmap"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        Self { pipeline, layout, sampler }
    }

    // level の段の、登録したテクスチャの範囲（余白を含む）だけを、1 つ上の段から作る
    fn generate(&self, device: &wgpu::Device, encoder: &mut wgpu::CommandEncoder, texture: &wgpu::Texture, placement: &Placement, level: u32) {
        let view = |mip: u32| {
            texture.create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::D2),
                base_mip_level: mip,
                mip_level_count: Some(1),
                base_array_layer: placement.layer,
                array_layer_count: Some(1),
                ..Default::default()
            })
        };
        let source = view(level - 1);
        let target = view(level);
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Lonas mipmap"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&source) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            ],
        });
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Lonas mipmap"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        // 配置位置と大きさは 2^(段数 - 1) の倍数のため、どの段でも割り切れる（§11 ミップマップ）
        let (x, y, w, h) = (placement.outer_x >> level, placement.outer_y >> level, placement.outer_width >> level, placement.outer_height >> level);

        pass.set_viewport(0.0, 0.0, (texture.width() >> level) as f32, (texture.height() >> level) as f32, 0.0, 1.0);
        pass.set_scissor_rect(x, y, w.max(1), h.max(1));
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &bind_group, &[]);
        pass.draw(0..3, 0..1);
    }
}

// BGRA の絵・外の絵を、アトラスの場所へ描画で写す（blit.wgsl）
struct Blit {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
}

// blit.wgsl の Params
#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
struct BlitParams {
    origin: [u32; 2],
    size: [u32; 2],
}

impl Blit {
    fn new(device: &wgpu::Device) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Lonas atlas blit"),
            source: wgpu::ShaderSource::Wgsl(include_str!("blit.wgsl").into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Lonas atlas blit"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Lonas atlas blit"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Lonas atlas blit"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(FORMAT.into())],
            }),
            multiview_mask: None,
            cache: None,
        });

        Self { pipeline, layout }
    }

    // source（Bgra8Unorm、絵と同じ大きさ）を、アトラスの 0 段目の場所へ余白ごと写す
    fn copy(&self, device: &wgpu::Device, encoder: &mut wgpu::CommandEncoder, atlas: &wgpu::Texture, source: &wgpu::Texture, placement: &Placement) {
        assert_eq!((source.width(), source.height()), (placement.width, placement.height), "写し元の大きさが配置と違います");

        let params = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Lonas atlas blit"),
            contents: bytemuck::bytes_of(&BlitParams { origin: [placement.inner_x, placement.inner_y], size: [placement.width, placement.height] }),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let source_view = source.create_view(&wgpu::TextureViewDescriptor { mip_level_count: Some(1), ..Default::default() });
        let target = atlas.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2),
            base_mip_level: 0,
            mip_level_count: Some(1),
            base_array_layer: placement.layer,
            array_layer_count: Some(1),
            ..Default::default()
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Lonas atlas blit"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&source_view) },
                wgpu::BindGroupEntry { binding: 1, resource: params.as_entire_binding() },
            ],
        });
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Lonas atlas blit"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });

        pass.set_viewport(0.0, 0.0, atlas.width() as f32, atlas.height() as f32, 0.0, 1.0);
        pass.set_scissor_rect(placement.outer_x, placement.outer_y, placement.outer_width, placement.outer_height);
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &bind_group, &[]);
        pass.draw(0..3, 0..1);
    }
}
