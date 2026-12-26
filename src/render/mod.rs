// 描画（§10）：シェーダー・パイプライン・Compute のパス・描画のパス・テクスチャアトラス・uniform

pub(crate) mod antialiasing;
pub(crate) mod clip;
pub(crate) mod frame;
pub(crate) mod pipeline;
mod upscale;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod effect_tests;

use std::collections::{HashMap, HashSet};

use crate::config::{BindingConfig, BindingSlot, LonasConfig};
use crate::draw::{CameraFrame, Dimension, DrawCommand, DrawManagerCore, HeapRequest, SpaceKind};
use crate::gpu::DrawTarget;
use crate::gpu::color_target::ColorTargetEntry;
use crate::gpu::heap::Heap;
use crate::memory::ManagerId;
use crate::object::texture_binding::{AddressMode, MAX_TEXTURE_BINDINGS, TextureBinding, TextureSource};
use crate::slots::Slots;
use crate::resource::shader::BindingKind;
use crate::resource::{ResourceChange, ResourceManager, ShaderId};
use crate::texture::atlas::Atlas;
use crate::texture::glyph_atlas::GlyphAtlas;
use frame::{DrawResources, FramePlan, PlanInput, Strides};
pub(crate) use frame::TargetFormat;
use pipeline::{PipelineCache, ShaderEntry};

// cull.wgsl の Compute のパイプライン
pub(crate) struct Culling {
    pub layout: wgpu::BindGroupLayout,
    pub cull_compact: wgpu::ComputePipeline,
    pub transparent_keys: wgpu::ComputePipeline,
    pub bitonic_step: wgpu::ComputePipeline,
    pub transparent_emit: wgpu::ComputePipeline,
}

// DrawManager* × シェーダーごとの uniform の配列（§6 uniform の領域）
struct UniformBuffer {
    buffer: wgpu::Buffer,
    // 要素の数
    capacity: u32,
    // 要素の間隔（WGSL の配列の stride）
    stride: u64,
}

pub(crate) struct Renderer {
    bindings: BindingConfig,
    user_layouts: Vec<wgpu::BindGroupLayout>,
    pipeline_layout: wgpu::PipelineLayout,
    shaders: HashMap<ShaderId, ShaderEntry>,
    pipelines: PipelineCache,
    culling: Culling,
    atlas: Atlas,
    glyph_atlas: GlyphAtlas,
    uniforms: HashMap<(ManagerId, ShaderId), UniformBuffer>,
    // uniform を使わないシェーダーのバインディングに置く、すべて 0 のバッファ
    empty_uniform: wgpu::Buffer,
    uniform_initial_elements: u32,
    growth_factor: f32,
    post: antialiasing::PostProcess,
    // 描く解像度の引き伸ばし（§11 描く解像度）
    upscale: upscale::Upscale,
    strides: Strides,
    // シェーダーを指定していない Object を描かない警告を、一度だけ出す
    warned_missing_shader: HashSet<crate::object::instance_slots::ObjectId>,
    // 切り取りの警告（Object ごとに一度だけ）
    warned_clip: HashSet<(crate::object::instance_slots::ObjectId, &'static str)>,
    // マスクを使わない描画に置く、透明な 1 画素（§10 切り取り）
    empty_masks: wgpu::TextureView,
    // bind_texture で結んでいない番号に置く、透明な 1 画素とすべて 0 の表（§10 何枚かのテクスチャ）
    empty_texture: wgpu::TextureView,
    empty_texture_info: wgpu::Buffer,
    // bind_texture の読み方ごとのサンプラー
    texture_samplers: HashMap<SamplerKey, wgpu::Sampler>,
    // 結んだテクスチャの警告（Object ごとに一度だけ）
    warned_texture: HashSet<(crate::object::instance_slots::ObjectId, &'static str)>,
}

// bind_texture のサンプラー。アトラスの絵は読み方をシェーダーで行うため、いつも端を伸ばす
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
struct SamplerKey {
    address_u: AddressMode,
    address_v: AddressMode,
    filter: crate::config::FilterMode,
    mipmaps: bool,
}

// WGSL の LonasTextureInfo（32 バイト。lonas::wgsl::textures）
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
struct GpuTextureInfo {
    rect: [f32; 4],
    size: [f32; 2],
    flags: u32,
    _pad: u32,
}

const _: () = assert!(size_of::<GpuTextureInfo>() * MAX_TEXTURE_BINDINGS == crate::wgsl::TEXTURE_INFO_SIZE as usize);

// 表の間隔。uniform のオフセットの揃え（256 バイトまで）に合わせる
const TEXTURE_INFO_STRIDE: u64 = 256;
const TEXTURE_FLAG_ATLAS: u32 = 16;

// 1 つの結び方（§10 何枚かのテクスチャ）。8 つの絵・サンプラーと表
struct TextureSet {
    // 1 枚ずつ置いたテクスチャを texture() で読む物の、アトラスの場所に置く画像（§11 1 枚ずつ置くテクスチャ）
    atlas: Option<wgpu::TextureView>,
    views: Vec<wgpu::TextureView>,
    samplers: Vec<wgpu::Sampler>,
}

// 描画で読む色の絵（§10 色の絵）
pub(crate) struct EffectContext<'a> {
    pub color_targets: &'a Slots<ColorTargetEntry>,
}

// 描画のパスが読むマスク（§10 切り取り）
pub(crate) struct ClipContext<'a> {
    pub masks: clip::MaskSource<'a>,
    // シェーダーの masks の場所に置く画像。None なら透明な 1 画素
    pub masks_view: Option<&'a wgpu::TextureView>,
}

// 1 つの DrawManager* の、そのフレームの描画（end_frame の 5 と 6 の間で持ち回る）
pub(crate) struct PreparedDraw {
    plan: FramePlan,
    layout_space: SpaceKind,
    // 描き先。DrawManager* の描き先ごとのバッファを引く
    target: DrawTarget,
    // シェーダー × テクスチャの結び方ごとのバインドグループ（uniform の配列がシェーダーごとのため）
    user_bind_groups: HashMap<(ShaderId, Option<u32>), Vec<wgpu::BindGroup>>,
    // まとまりごとの set_scissor_rect の範囲（x, y, 幅, 高さ）。幅か高さが 0 なら描かない（§10 切り取り）
    scissors: Vec<[u32; 4]>,
}

impl Renderer {
    pub(crate) fn new(device: &wgpu::Device, queue: &wgpu::Queue, config: &LonasConfig) -> Self {
        let bindings = config.bindings;
        let user_layouts = pipeline::bind_group_layouts(device, &bindings);
        let layout_refs: Vec<Option<&wgpu::BindGroupLayout>> = user_layouts.iter().map(Some).collect();
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Lonas user"),
            bind_group_layouts: &layout_refs,
            immediate_size: 0,
        });
        let alignment = device.limits().min_uniform_buffer_offset_alignment as u64;
        let align = |size: u64| size.div_ceil(alignment) * alignment;

        Self {
            bindings,
            user_layouts,
            pipeline_layout,
            shaders: HashMap::new(),
            pipelines: PipelineCache::new(),
            culling: create_culling(device),
            atlas: Atlas::new(device, queue, config),
            glyph_atlas: GlyphAtlas::new(device, queue, config),
            uniforms: HashMap::new(),
            empty_uniform: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Lonas empty uniform"),
                size: 256,
                usage: wgpu::BufferUsages::STORAGE,
                mapped_at_creation: false,
            }),
            uniform_initial_elements: config.memory.uniform_initial_elements.max(1),
            growth_factor: config.dynamic_growth_factor,
            post: antialiasing::PostProcess::new(device),
            upscale: upscale::Upscale::new(device),
            strides: Strides {
                camera: align(crate::wgsl::CAMERA_SIZE as u64),
                params: align(size_of::<frame::GpuParams>() as u64),
            },
            warned_missing_shader: HashSet::new(),
            warned_clip: HashSet::new(),
            empty_masks: crate::gpu::mask::empty_masks(device),
            empty_texture: empty_texture(device),
            empty_texture_info: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Lonas empty texture info"),
                size: TEXTURE_INFO_STRIDE,
                usage: wgpu::BufferUsages::UNIFORM,
                mapped_at_creation: false,
            }),
            texture_samplers: HashMap::new(),
            warned_texture: HashSet::new(),
        }
    }

    // end_frame の「2. リソースの反映」
    // テクスチャのミップマップ・写しの命令は encoder（そのフレームのもの）に記録し、テクスチャごとには submit しない（§11 ミップマップ）
    pub(crate) fn apply_resource_changes(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        resources: &mut ResourceManager,
    ) {
        self.apply_shader_and_texture_changes(device, queue, encoder, resources);

        // グリフ：そのフレームに作った・追い出されていたのに使ったグリフを置く（§13 グリフの番号と、追い出した後）
        #[cfg(feature = "text")]
        {
            let frame = resources.text_frame();
            self.glyph_atlas.apply(device, queue, resources.bitmap_cache_mut(), frame);
        }
    }

    // シェーダーとテクスチャの変更だけを反映する（グリフはフレームの区切りで置くので、ここでは触らない）
    // end_frame と GpuContext::flush_resources が使う
    pub(crate) fn apply_shader_and_texture_changes(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        resources: &mut ResourceManager,
    ) {
        let mut uploads = crate::texture::atlas::Uploads { device, queue, encoder };

        for change in resources.take_changes() {
            match change {
                ResourceChange::ShaderAdded(id) => {
                    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                        label: Some("Lonas user shader"),
                        source: wgpu::ShaderSource::Wgsl(resources.shader_source(id).into()),
                    });
                    let reflection = resources.shader_reflection(id).clone();
                    let mask_module = crate::resource::shader::mask_module(resources.shader_module(id));

                    self.shaders.insert(id, ShaderEntry { module, mask_module, reflection });
                }
                ResourceChange::ShaderRemoved(id) => {
                    self.shaders.remove(&id);
                    self.pipelines.remove_shader(id);
                    self.uniforms.retain(|&(_, shader), _| shader != id);
                }
                ResourceChange::TextureAdded(id) => {
                    // 転送した後、ResourceManager 側の画像は捨てる（§11 GPU との分担）
                    if let Some(data) = resources.take_texture_data(id) {
                        self.atlas.add(&mut uploads, id.slot(), resources.texture_placement(id), data);
                    }
                }
                ResourceChange::TextureUpdated(id) => {
                    if let Some(data) = resources.take_texture_data(id) {
                        self.atlas.update(&mut uploads, id.slot(), data);
                    }
                }
                ResourceChange::TextureRemoved(id) => self.atlas.remove(id.slot()),
            }
        }
    }

    // 描画の順を決め、パイプラインを用意し、Compute を記録する（end_frame の 4・5）
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        heap: &Heap,
        resources: &ResourceManager,
        manager: &mut DrawManagerCore,
        destination: DrawTarget,
        cameras: &[Option<CameraFrame>],
        all_camera_slots: &[u32],
        target: TargetFormat,
        target_size: (u32, u32),
        clip: ClipContext<'_>,
        effects: &EffectContext<'_>,
        frame: u64,
    ) -> Option<PreparedDraw> {
        let mut shaders = Vec::with_capacity(manager.draw_commands.len());

        for command in &manager.draw_commands {
            match command.settings.shader {
                Some(id) => {
                    // 無効な ID は end では判定できないため、ここで判定する（§11 登録解除）
                    assert!(resources.owns_shader(id), "別の ResourceManager の ShaderId です");
                    assert!(resources.is_shader_valid(id), "登録解除済みの ShaderId を使う Object があります");
                    shaders.push(Some(id));
                }
                None => {
                    if self.warned_missing_shader.insert(command.object) {
                        log::warn!("shader() を呼んでいない Object は描きません");
                    }
                    shaders.push(None);
                }
            }
        }

        for command in &manager.draw_commands {
            if let Some(texture) = command.settings.texture {
                assert!(resources.owns_texture(texture), "別の ResourceManager の TextureId です");
                assert!(resources.is_texture_valid(texture), "登録解除済みの TextureId を使う Object があります");
            }
        }

        // 描き先が違う物は描かない（§10 色の絵）
        let color_destination = match destination {
            DrawTarget::Color(id) => Some(id),
            DrawTarget::Surface(_) => None,
        };
        let mut commands = Vec::new();
        let mut keys = Vec::new();
        let mut camera_slots = Vec::new();

        for ((command, &shader), &slot) in manager.draw_commands.iter().zip(&shaders).zip(all_camera_slots) {
            if command.effect.target == color_destination {
                commands.push(command);
                keys.push(frame::pipeline_key(command, manager, shader, target));
                camera_slots.push(slot);
            }
        }

        let (clip_indices, clip_table) = clip::build_clips(&commands, cameras, &camera_slots, &clip.masks, &mut self.warned_clip);
        let (texture_sets, backdrops, sets, set_infos) = self.build_texture_sets(device, resources, &commands, &keys, destination, effects);
        let plan = FramePlan::build(
            manager,
            heap,
            PlanInput {
                commands: &commands,
                keys: &keys,
                camera_slots: &camera_slots,
                clip_indices: &clip_indices,
                texture_sets: &texture_sets,
                backdrops: &backdrops,
                color_target: color_destination.is_some(),
            },
        );

        if plan.is_empty() {
            return None;
        }

        let scissors = plan
            .batches
            .iter()
            .map(|batch| match batch.clip_rect {
                Some(rect) => clip::scissor(rect, cameras.get(batch.camera as usize).and_then(Option::as_ref), target_size),
                None => [0, 0, target_size.0, target_size.1],
            })
            .collect();

        for batch in &plan.batches {
            let shader = &self.shaders[&batch.key.shader];
            self.pipelines.prepare(device, &self.pipeline_layout, &self.bindings, shader, batch.key, frame);
        }

        let dimension = manager.dimension;
        let instance_space = match dimension {
            Dimension::Two => SpaceKind::Instance2D,
            Dimension::Three => SpaceKind::Instance3D,
        };
        let instance_buffer = heap.buffer(instance_space).expect("インスタンスのヒープがありません");
        let manager_id = manager.id;
        let layout_space = SpaceKind::Vertex(manager.layout);
        let resources = manager.surface_resources(device, destination, frame);

        frame::record_compute(device, queue, encoder, &self.culling, resources, &plan, cameras, instance_buffer, dimension, &self.strides, frame);
        resources.clips.write(device, queue, bytemuck::cast_slice(&clip_table));

        #[cfg(test)]
        {
            resources.last_batches = plan.batches.iter().map(|batch| (batch.args_start, batch.args_count)).collect();
        }

        if !set_infos.is_empty() {
            let bytes: Vec<u8> = set_infos
                .iter()
                .flat_map(|infos| {
                    let mut block = bytemuck::cast_slice::<GpuTextureInfo, u8>(infos).to_vec();
                    block.resize(TEXTURE_INFO_STRIDE as usize, 0);
                    block
                })
                .collect();

            resources.texture_info.write(device, queue, &bytes);
        }

        let mut user_bind_groups = HashMap::new();
        let masks_view = clip.masks_view.unwrap_or(&self.empty_masks);

        // 前のフレームの物。つなぐ物が同じ間は使い回し、このフレームに使わなかった物は捨てる
        let mut cached = std::mem::take(&mut resources.user_bind_groups);

        for batch in &plan.batches {
            let key = (batch.key.shader, batch.texture_set);

            user_bind_groups.entry(key).or_insert_with(|| {
                let set = batch.texture_set.map(|index| (&sets[index as usize], index));
                self.user_bind_groups(
                    device,
                    resources,
                    cached.entry(key).or_default(),
                    heap,
                    instance_space,
                    manager_id,
                    batch.key.shader,
                    masks_view,
                    set,
                    frame,
                )
            });
        }

        cached.retain(|_, groups| groups.last_used == frame);
        resources.user_bind_groups = cached;

        Some(PreparedDraw { plan, layout_space, target: destination, user_bind_groups, scissors })
    }

    // 準備した描画を、描画のパスに記録する（end_frame の 6）
    pub(crate) fn draw(&self, pass: &mut wgpu::RenderPass<'_>, heap: &Heap, manager: &DrawManagerCore, prepared: &PreparedDraw) {
        self.draw_batches(pass, heap, manager, prepared, 0..prepared.plan.batches.len());
    }

    // backdrop（§10 ここまで描いた物の写し）で描画のパスを区切る所。(その前に写すか, まとまりの範囲)
    pub(crate) fn segments(prepared: &PreparedDraw) -> Vec<(bool, std::ops::Range<usize>)> {
        let batches = &prepared.plan.batches;
        let mut segments = Vec::new();
        let mut start = 0;

        for (index, batch) in batches.iter().enumerate() {
            if batch.backdrop && index > start {
                segments.push((batches[start].backdrop, start..index));
                start = index;
            }
        }

        segments.push((batches.get(start).is_some_and(|batch| batch.backdrop), start..batches.len()));
        segments
    }

    // まとまりの範囲だけを描く
    pub(crate) fn draw_batches(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        heap: &Heap,
        manager: &DrawManagerCore,
        prepared: &PreparedDraw,
        range: std::ops::Range<usize>,
    ) {
        let resources = &manager.resources.get(&prepared.target).expect("描画のバッファがありません").0;
        let (Some(vertices), Some(indices)) = (heap.buffer(prepared.layout_space), heap.buffer(SpaceKind::Index)) else { return };

        pass.set_vertex_buffer(0, vertices.slice(..));
        pass.set_index_buffer(indices.slice(..), wgpu::IndexFormat::Uint32);

        for (batch, scissor) in prepared.plan.batches[range.clone()].iter().zip(&prepared.scissors[range]) {
            // 切り取りの四角が画面の外なら描かない（§10 切り取り）
            if scissor[2] == 0 || scissor[3] == 0 {
                continue;
            }

            pass.set_scissor_rect(scissor[0], scissor[1], scissor[2], scissor[3]);
            pass.set_pipeline(self.pipelines.get(&batch.key));

            for (group, bind_group) in prepared.user_bind_groups[&(batch.key.shader, batch.texture_set)].iter().enumerate() {
                let offsets = self.camera_offsets(group as u32, batch.camera);
                pass.set_bind_group(group as u32, bind_group, &offsets);
            }

            let Some(objects) = prepared.plan.direct_objects(batch) else {
                pass.multi_draw_indexed_indirect(&resources.args.buffer, frame::args_offset(batch.args_start), batch.args_count);
                continue;
            };

            for object in objects.iter().filter(|object| object.instance_count > 0) {
                pass.draw_indexed(
                    object.first_index..object.first_index + object.index_count,
                    object.base_vertex,
                    object.order_base..object.order_base + object.instance_count,
                );
            }
        }
    }

    // アンチエイリアスの後処理（FXAA・TAA）を記録する（§11 アンチエイリアス）
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn post_process(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        targets: &mut antialiasing::FrameTargets,
        surface: &wgpu::TextureView,
        format: wgpu::TextureFormat,
        taa: &crate::config::TaaConfig,
        history_valid: bool,
    ) {
        self.post.record(device, queue, encoder, targets, surface, format, taa, history_valid);
    }

    // 小さく描いた絵を、サーフェスいっぱいに引き伸ばす（§11 描く解像度）
    pub(crate) fn upscale(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        source: &wgpu::TextureView,
        surface: &wgpu::TextureView,
        format: wgpu::TextureFormat,
    ) {
        self.upscale.record(device, encoder, source, surface, format);
    }

    pub(crate) fn collect_unused(&mut self, frame: u64, unused_frames: u32) {
        self.pipelines.collect_unused(frame, unused_frames);
    }

    // カメラは動的オフセットで切り替える。動的オフセットは binding の番号の順に並べる
    fn camera_offsets(&self, group: u32, camera: u32) -> Vec<u32> {
        let mut slots: Vec<BindingSlot> =
            [self.bindings.camera, self.bindings.previous_camera].into_iter().filter(|slot| slot.group == group).collect();
        slots.sort_by_key(|slot| slot.binding);

        slots.iter().map(|_| (camera as u64 * self.strides.camera) as u32).collect()
    }

    // uniform の値を、DrawManager* × シェーダーのバッファの要素へコピーする（§6 uniform の領域）
    // 要素が足りなければ、より大きなバッファを作り、既存の内容をコピーして差し替える（別のバッファ同士のためコピーは 1 回）
    pub(crate) fn write_uniforms(&mut self, device: &wgpu::Device, encoder: &mut wgpu::CommandEncoder, manager: &DrawManagerCore) {
        for request in &manager.heap_requests {
            let HeapRequest::WriteUniform { shader, slot, chunk, ref range } = *request else { continue };
            let entry = self.shaders.get(&shader).expect("登録されていないシェーダーの uniform です");
            let binding = self.bindings.uniform;
            let element = entry
                .reflection
                .binding(binding.group, binding.binding)
                .filter(|info| matches!(info.kind, BindingKind::Storage { read_only: true }))
                .and_then(|info| info.array_element)
                .unwrap_or_else(|| {
                    panic!(
                        "uniform() を呼んだ Object のシェーダーに、uniform の配列（group {}, binding {} の var<storage, read> の配列）がありません",
                        binding.group, binding.binding,
                    )
                });
            let size = range.end - range.start;

            // T の大きさが WGSL の要素の大きさと違う場合は panic（§11 uniform の型の検査）。4 バイトへの詰め物は許す
            assert!(
                size == (element.size as u64).div_ceil(4) * 4,
                "uniform() に渡した型の大きさ（{size} バイト）が、シェーダーの uniform の要素の大きさ（{} バイト）と違います",
                element.size,
            );

            let key = (manager.id, shader);
            let initial = self.uniform_initial_elements;
            let growth = self.growth_factor;
            let stride = element.stride as u64;
            let uniform = self.uniforms.entry(key).or_insert_with(|| UniformBuffer {
                buffer: create_uniform_buffer(device, initial as u64 * stride),
                capacity: initial,
                stride,
            });

            if slot >= uniform.capacity {
                let capacity = ((uniform.capacity as f32 * growth).ceil() as u32).max(slot + 1);
                let buffer = create_uniform_buffer(device, capacity as u64 * stride);

                encoder.copy_buffer_to_buffer(&uniform.buffer, 0, &buffer, 0, uniform.buffer.size());
                *uniform = UniformBuffer { buffer, capacity, stride };
            }

            encoder.copy_buffer_to_buffer(manager.staging.buffer(chunk), range.start, &uniform.buffer, slot as u64 * uniform.stride, size);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn user_bind_groups(
        &self,
        device: &wgpu::Device,
        resources: &DrawResources,
        cached: &mut frame::CachedBindGroups,
        heap: &Heap,
        instance_space: SpaceKind,
        manager: ManagerId,
        shader: ShaderId,
        masks: &wgpu::TextureView,
        set: Option<(&TextureSet, u32)>,
        frame: u64,
    ) -> Vec<wgpu::BindGroup> {
        let instances = heap.buffer(instance_space).expect("インスタンスのヒープがありません");
        // 前のフレームのインスタンス。TAA を使わないフレームは写していないため、現在と同じもの
        let previous_instances = heap.previous_buffer(instance_space).unwrap_or(instances);
        let previous_camera = wgpu::BindingResource::Buffer(wgpu::BufferBinding {
            buffer: &resources.previous_cameras.buffer,
            offset: 0,
            size: wgpu::BufferSize::new(crate::wgsl::CAMERA_SIZE as u64),
        });
        let b = &self.bindings;
        let camera = wgpu::BindingResource::Buffer(wgpu::BufferBinding {
            buffer: &resources.cameras.buffer,
            offset: 0,
            size: wgpu::BufferSize::new(crate::wgsl::CAMERA_SIZE as u64),
        });
        let uniform = self.uniforms.get(&(manager, shader)).map_or(&self.empty_uniform, |uniform| &uniform.buffer);
        let mut all = vec![
            (b.camera, camera),
            (b.instances, instances.as_entire_binding()),
            (b.instance_order, resources.order.buffer.as_entire_binding()),
            (b.atlas_texture, wgpu::BindingResource::TextureView(set.and_then(|(set, _)| set.atlas.as_ref()).unwrap_or(self.atlas.view()))),
            (b.atlas_sampler, wgpu::BindingResource::Sampler(self.atlas.sampler())),
            (b.texture_rects, self.atlas.rects().as_entire_binding()),
            (b.uniform, uniform.as_entire_binding()),
            (b.previous_camera, previous_camera),
            (b.previous_instances, previous_instances.as_entire_binding()),
            (b.glyph_atlas_r8, wgpu::BindingResource::TextureView(self.glyph_atlas.r8_view())),
            (b.glyph_atlas_rgba, wgpu::BindingResource::TextureView(self.glyph_atlas.rgba_view())),
            (b.glyph_sampler, wgpu::BindingResource::Sampler(self.glyph_atlas.sampler())),
            (b.glyph_rects, self.glyph_atlas.rects().as_entire_binding()),
            (b.clips, resources.clips.buffer.as_entire_binding()),
            (b.instance_clips, resources.instance_clips.buffer.as_entire_binding()),
            (b.masks, wgpu::BindingResource::TextureView(masks)),
        ];

        // bind_texture の 8 枚（§10 何枚かのテクスチャ）。結んでいなければ透明な 1 画素
        for i in 0..MAX_TEXTURE_BINDINGS {
            let (view, sampler) = match set {
                Some((set, _)) => (&set.views[i], &set.samplers[i]),
                None => (&self.empty_texture, self.atlas.sampler()),
            };

            all.push((b.texture_slot(i as u32), wgpu::BindingResource::TextureView(view)));
            all.push((b.texture_slot(8 + i as u32), wgpu::BindingResource::Sampler(sampler)));
        }

        let info = match set {
            Some((_, index)) => wgpu::BufferBinding {
                buffer: &resources.texture_info.buffer,
                offset: index as u64 * TEXTURE_INFO_STRIDE,
                size: wgpu::BufferSize::new(crate::wgsl::TEXTURE_INFO_SIZE as u64),
            },
            None => wgpu::BufferBinding { buffer: &self.empty_texture_info, offset: 0, size: None },
        };

        all.push((b.texture_slot(16), wgpu::BindingResource::Buffer(info)));

        let (slots, bound): (Vec<BindingSlot>, Vec<wgpu::BindingResource>) = all.into_iter().unzip();

        cached.get(&bound, frame, |bound| {
            self.user_layouts
                .iter()
                .enumerate()
                .map(|(group, layout)| {
                    let entries: Vec<wgpu::BindGroupEntry> = slots
                        .iter()
                        .zip(bound)
                        .filter(|(slot, _)| slot.group == group as u32)
                        .map(|(slot, resource)| wgpu::BindGroupEntry { binding: slot.binding, resource: resource.clone() })
                        .collect();

                    device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("Lonas user"), layout, entries: &entries })
                })
                .collect()
        })
    }

    // 物ごとの結び方（§10 何枚かのテクスチャ）。同じ結び方は 1 つにまとめる
    // 返す値：物ごとの結び方の番号・物ごとに写すか・結び方ごとの絵とサンプラー・結び方ごとの表
    #[allow(clippy::type_complexity)]
    fn build_texture_sets(
        &mut self,
        device: &wgpu::Device,
        resources: &ResourceManager,
        commands: &[&DrawCommand],
        keys: &[Option<pipeline::PipelineKey>],
        destination: DrawTarget,
        effects: &EffectContext<'_>,
    ) -> (Vec<Option<u32>>, Vec<bool>, Vec<TextureSet>, Vec<[GpuTextureInfo; MAX_TEXTURE_BINDINGS]>) {
        let mut set_of = Vec::with_capacity(commands.len());
        let mut backdrops = Vec::with_capacity(commands.len());
        let mut sets = Vec::new();
        let mut infos = Vec::new();
        #[allow(clippy::type_complexity)]
        let mut index_of: HashMap<([Option<TextureBinding>; MAX_TEXTURE_BINDINGS], Option<u8>, Option<u32>), u32> = HashMap::new();
        let color_destination = match destination {
            DrawTarget::Color(id) => Some(id),
            DrawTarget::Surface(_) => None,
        };

        for (command, key) in commands.iter().zip(keys) {
            let effect = &command.effect;

            // 1 枚ずつ置いたテクスチャは、アトラスの場所の画像を差し替えて読む
            let separate = command.settings.texture.map(|id| id.slot()).filter(|&slot| self.atlas.separate_view(slot).is_some());

            if key.is_none() || !effect.binds_textures() && separate.is_none() {
                set_of.push(None);
                backdrops.push(false);
                continue;
            }

            // 写しは色の絵に描く時だけ（サーフェスは写せない）
            let backdrop = match (effect.backdrop, color_destination) {
                (Some(slot), Some(_)) => Some(slot),
                (Some(_), None) => {
                    if self.warned_texture.insert((command.object, "backdrop")) {
                        log::warn!("backdrop() はサーフェスに描く時は使えません。その番号は透明な黒を読みます");
                    }
                    None
                }
                (None, _) => None,
            };

            backdrops.push(backdrop.is_some());

            let set_key = (effect.textures, effect.backdrop, separate);
            let index = match index_of.get(&set_key) {
                Some(&index) => index,
                None => {
                    let mut views = Vec::with_capacity(MAX_TEXTURE_BINDINGS);
                    let mut samplers = Vec::with_capacity(MAX_TEXTURE_BINDINGS);
                    let mut info = [GpuTextureInfo::default(); MAX_TEXTURE_BINDINGS];

                    for (slot, slot_info_out) in info.iter_mut().enumerate() {
                        let resolved = if effect.backdrop == Some(slot as u8) {
                            backdrop.and_then(|_| {
                                let entry = effects.color_targets.get(color_destination?.0)?;
                                let (_, view) = entry.backdrop.as_ref()?;
                                let (w, h) = entry.size;
                                let clamp = TextureBinding::new(color_destination?);
                                Some((view.clone(), self.texture_sampler(device, clamp, false), full_info(w, h, 0)))
                            })
                        } else {
                            effect.textures[slot].and_then(|binding| {
                                self.resolve_binding(device, resources, binding, command.object, color_destination, effects)
                            })
                        };
                        let (view, sampler, slot_info) =
                            resolved.unwrap_or_else(|| (self.empty_texture.clone(), self.atlas.sampler().clone(), GpuTextureInfo::default()));

                        views.push(view);
                        samplers.push(sampler);
                        *slot_info_out = slot_info;
                    }

                    let atlas = separate.and_then(|slot| self.atlas.separate_view(slot).cloned());

                    sets.push(TextureSet { atlas, views, samplers });
                    infos.push(info);
                    index_of.insert(set_key, sets.len() as u32 - 1);
                    sets.len() as u32 - 1
                }
            };

            set_of.push(Some(index));
        }

        (set_of, backdrops, sets, infos)
    }

    // 1 つの番号の絵・サンプラー・表。読めない時は None（透明な黒を読む）
    #[allow(clippy::too_many_arguments)]
    fn resolve_binding(
        &mut self,
        device: &wgpu::Device,
        resources: &ResourceManager,
        binding: TextureBinding,
        object: crate::object::instance_slots::ObjectId,
        color_destination: Option<crate::gpu::ColorTargetId>,
        effects: &EffectContext<'_>,
    ) -> Option<(wgpu::TextureView, wgpu::Sampler, GpuTextureInfo)> {
        let address = |mode: AddressMode| match mode {
            AddressMode::ClampToEdge => 0,
            AddressMode::Repeat => 1,
            AddressMode::MirrorRepeat => 2,
        };
        let flags = address(binding.address_u) | address(binding.address_v) << 2;

        match binding.source {
            TextureSource::Atlas(id) => {
                // texture() と同じく、別の ResourceManager の・解除した ID は誤用（§11 登録解除）
                assert!(resources.owns_texture(id), "別の ResourceManager の TextureId です");
                assert!(resources.is_texture_valid(id), "登録解除済みの TextureId を bind_texture で結んだ Object があります");

                let placement = self.atlas.placement(id.slot())?;
                let (view, rect) = self.atlas.bound(id.slot())?;
                let mipmaps = self.atlas.mip_level_count() > 1;
                let clamp = TextureBinding { address_u: AddressMode::ClampToEdge, address_v: AddressMode::ClampToEdge, ..binding };
                let info = GpuTextureInfo {
                    rect,
                    size: [placement.width as f32, placement.height as f32],
                    flags: flags | TEXTURE_FLAG_ATLAS,
                    _pad: 0,
                };

                Some((view, self.texture_sampler(device, clamp, mipmaps), info))
            }
            TextureSource::ColorTarget(id) => {
                assert!(effects.color_targets.owns(id.0), "別の GpuContext の ColorTargetId です");

                let Some(entry) = effects.color_targets.get(id.0) else {
                    if self.warned_texture.insert((object, "removed")) {
                        log::warn!("bind_texture の色の絵が消されています。透明な黒を読みます");
                    }
                    return None;
                };

                // 同じテクスチャを使う色の絵（share_color_target）も、描きながらは読めない
                let drawing = color_destination.and_then(|drawing| effects.color_targets.get(drawing.0));

                if drawing.is_some_and(|drawing| drawing.texture == entry.texture) {
                    if self.warned_texture.insert((object, "self")) {
                        log::warn!("bind_texture で、描いている色の絵を読もうとしました。透明な黒を読みます（backdrop を使う）");
                    }
                    return None;
                }

                let (w, h) = entry.size;
                Some((entry.view.clone(), self.texture_sampler(device, binding, false), full_info(w, h, flags)))
            }
        }
    }

    fn texture_sampler(&mut self, device: &wgpu::Device, binding: TextureBinding, mipmaps: bool) -> wgpu::Sampler {
        let key = SamplerKey { address_u: binding.address_u, address_v: binding.address_v, filter: binding.filter, mipmaps };

        self.texture_samplers
            .entry(key)
            .or_insert_with(|| {
                let address = |mode: AddressMode| match mode {
                    AddressMode::ClampToEdge => wgpu::AddressMode::ClampToEdge,
                    AddressMode::Repeat => wgpu::AddressMode::Repeat,
                    AddressMode::MirrorRepeat => wgpu::AddressMode::MirrorRepeat,
                };
                let filter = match key.filter {
                    crate::config::FilterMode::Nearest => wgpu::FilterMode::Nearest,
                    crate::config::FilterMode::Linear => wgpu::FilterMode::Linear,
                };

                device.create_sampler(&wgpu::SamplerDescriptor {
                    label: Some("Lonas bind_texture"),
                    address_mode_u: address(key.address_u),
                    address_mode_v: address(key.address_v),
                    mag_filter: filter,
                    min_filter: filter,
                    mipmap_filter: match (key.mipmaps, key.filter) {
                        (true, crate::config::FilterMode::Linear) => wgpu::MipmapFilterMode::Linear,
                        _ => wgpu::MipmapFilterMode::Nearest,
                    },
                    ..Default::default()
                })
            })
            .clone()
    }

    #[cfg(test)]
    pub(crate) fn atlas(&self) -> &Atlas {
        &self.atlas
    }

    #[cfg(test)]
    pub(crate) fn glyph_atlas(&self) -> &GlyphAtlas {
        &self.glyph_atlas
    }

    #[cfg(test)]
    pub(crate) fn pipeline_count(&self) -> usize {
        self.pipelines.len()
    }
}

fn create_culling(device: &wgpu::Device) -> Culling {
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("Lonas cull"),
        source: wgpu::ShaderSource::Wgsl(include_str!("cull.wgsl").into()),
    });
    let storage = |binding: u32, read_only: bool| wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    };
    let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("Lonas cull"),
        entries: &[
            storage(0, true),
            storage(1, true),
            storage(2, true),
            storage(3, false),
            storage(4, false),
            storage(5, false),
            storage(6, false),
            storage(8, false),
            wgpu::BindGroupLayoutEntry {
                binding: 7,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: wgpu::BufferSize::new(size_of::<frame::GpuParams>() as u64),
                },
                count: None,
            },
        ],
    });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("Lonas cull"),
        bind_group_layouts: &[Some(&layout)],
        immediate_size: 0,
    });
    let pipeline = |entry_point: &str| {
        device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some(entry_point),
            layout: Some(&pipeline_layout),
            module: &module,
            entry_point: Some(entry_point),
            compilation_options: Default::default(),
            cache: None,
        })
    };

    Culling {
        cull_compact: pipeline("cull_compact"),
        transparent_keys: pipeline("transparent_keys"),
        bitonic_step: pipeline("bitonic_step"),
        transparent_emit: pipeline("transparent_emit"),
        layout,
    }
}

// 色の絵・写しの表（絵の全体）
fn full_info(width: u32, height: u32, flags: u32) -> GpuTextureInfo {
    GpuTextureInfo { rect: [0.0, 0.0, 1.0, 1.0], size: [width as f32, height as f32], flags, _pad: 0 }
}

// 透明な黒の 1 画素（sRGB。色の絵と同じ形式）
fn empty_texture(device: &wgpu::Device) -> wgpu::TextureView {
    device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("Lonas empty texture"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: crate::gpu::color_target::COLOR_TARGET_FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        })
        .create_view(&wgpu::TextureViewDescriptor::default())
}

fn create_uniform_buffer(device: &wgpu::Device, size: u64) -> wgpu::Buffer {
    // 作った時点ですべて 0。要素 0 は予約（uniform() を呼ばなかった Object* が指す、§6 uniform の領域）
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Lonas uniform"),
        size: size.max(256).div_ceil(4) * 4,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    })
}
