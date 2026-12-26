// 描画のテスト（段階 6 の終わりの条件）。ウィンドウのない描画先に描き、画素を読み戻して確かめる
// GPU がない環境では飛ばす

use crate::color::Color;
use crate::config::tests::sample_config;
use crate::config::{Blend, CullMode};
use crate::draw::{Camera2D, Camera3D, DrawManager2D, DrawManager3D, ProjectionMode};
use crate::draw::DrawView;
use crate::gpu::{GpuContext, MaskDraw, MaskTargetId, SurfaceDraw, SurfaceId};
use crate::instance::{Instance2D, Instance3D, Visibility};
use crate::math::{Matrix4f, Quaternion, Rect, RoundedRect, Vector2f, Vector3f};
use crate::memory::MemoryUpdateType;
use crate::object::{Dash, JointType, Object2D, Object3D, PaintType};
use crate::resource::{ResourceConfig, ResourceManager, ShaderId};
use crate::vertex::{Vertex, VertexLayout};
use crate::wgsl::STRUCTS;

const SIZE: u32 = 64;

const SHADER_2D: &str = "
@group(0) @binding(0) var<uniform> camera: Camera;
@group(0) @binding(1) var<storage, read> instances: array<Instance2D>;
@group(0) @binding(2) var<storage, read> instance_order: array<u32>;

struct VertexOut { @builtin(position) clip: vec4<f32>, @location(0) color: vec4<f32> }

@vertex
fn vs(@location(0) position: vec3<f32>, @location(1) color: vec4<f32>, @builtin(instance_index) index: u32) -> VertexOut {
    let inst = instances[instance_order[index]];
    let world = position.xy * inst.scale + inst.position;
    return VertexOut(camera.view_projection * vec4(world, 0.0, 1.0), color * inst.color);
}

@fragment
fn fs(in: VertexOut) -> @location(0) vec4<f32> { return in.color; }
";

const SHADER_3D: &str = "
@group(0) @binding(0) var<uniform> camera: Camera;
@group(0) @binding(1) var<storage, read> instances: array<Instance3D>;
@group(0) @binding(2) var<storage, read> instance_order: array<u32>;

struct VertexOut { @builtin(position) clip: vec4<f32>, @location(0) color: vec4<f32> }

@vertex
fn vs(@location(0) position: vec3<f32>, @location(1) color: vec4<f32>, @builtin(instance_index) index: u32) -> VertexOut {
    let inst = instances[instance_order[index]];
    return VertexOut(camera.view_projection * inst.transform * vec4(position, 1.0), color * inst.color);
}

@fragment
fn fs(in: VertexOut) -> @location(0) vec4<f32> { return in.color; }
";

struct Scene {
    gpu: GpuContext,
    surface: SurfaceId,
    resources: ResourceManager,
    shader: ShaderId,
}

// 画素の色を確かめるため、テクスチャは補間しない（Nearest）
fn test_config() -> crate::config::LonasConfig {
    let mut config = sample_config();
    config.texture_atlas.filter = crate::config::FilterMode::Nearest;
    config
}

// test_config と同じ texture_atlas の ResourceConfig
fn resource_config() -> ResourceConfig {
    ResourceConfig { texture_atlas: test_config().texture_atlas, ..ResourceConfig::for_tests() }
}

fn scene(shader: &str) -> Option<Scene> {
    scene_with(shader, test_config())
}

// texture_atlas を変えた Scene。ResourceConfig にも同じ値を渡す
fn scene_with(shader: &str, config: crate::config::LonasConfig) -> Option<Scene> {
    let texture_atlas = config.texture_atlas;
    let mut gpu = match GpuContext::new_headless(config) {
        Ok(gpu) => gpu,
        Err(error) => {
            eprintln!("GPU を使うテストを飛ばします: {error}");
            return None;
        }
    };
    let surface = gpu.add_offscreen(SIZE, SIZE);
    let mut resources = ResourceManager::new(ResourceConfig { texture_atlas, ..ResourceConfig::for_tests() });
    let shader = resources.register_shader(&format!("{STRUCTS}{shader}")).unwrap();

    Some(Scene { gpu, surface, resources, shader })
}

fn pixel(pixels: &[[u8; 4]], x: u32, y: u32) -> [u8; 4] {
    pixels[(y * SIZE + x) as usize]
}

// 色が近いか（sRGB の 8 ビットで ±3）
fn assert_color(actual: [u8; 4], expected: [u8; 3], message: &str) {
    let close = actual.iter().zip(expected).all(|(&a, e)| (a as i32 - e as i32).abs() <= 3);
    assert!(close, "{message}: {actual:?} は {expected:?} に近くありません");
}

// 0〜size の正方形（2D は左上が原点、y が下向き）
fn square_2d(object: &mut Object2D, size: f32) {
    for (x, y) in [(0.0, 0.0), (size, 0.0), (size, size), (0.0, size)] {
        object.vertex(Vertex::new_position_color(x, y, 0.0, 1.0, 1.0, 1.0, 1.0));
    }
}

fn square_object_2d(scene: &Scene, color: Color, position: Vector2f) -> Object2D {
    let mut object = Object2D::new(&scene.gpu);
    object.memory_update_type(MemoryUpdateType::Dynamic).paint_type(PaintType::Fill).shader(scene.shader).cull_mode(CullMode::None);
    object.add_instance(Instance2D { position, color, ..Instance2D::default() });
    object
}

fn draw_2d(scene: &mut Scene, manager: &mut DrawManager2D, objects: &mut [&mut Object2D], size: f32) -> Vec<[u8; 4]> {
    scene.gpu.begin_frame();

    for object in objects.iter_mut() {
        object.begin();
        square_2d(object, size);
        object.end(manager);
    }

    scene.gpu.end_frame(&mut scene.resources, &[SurfaceDraw {
        surface: scene.surface,
        clear_color: Some(Color::BLACK),
        views: &[DrawView::new(&*manager)],
        masks: &[],
    }], &mut [manager])
    .unwrap();

    scene.gpu.read_pixels(scene.surface)
}

// ---- 線：Stroke（§10）----

// (8, 32) から (56, 32) への太さ 4 の白い横線を描く。cull_mode は既定（Back）のままにし、三角形の向きも確かめる
fn draw_stroke(scene: &mut Scene, joint_type: JointType, dash: Option<Dash>) -> Vec<[u8; 4]> {
    let mut manager = manager_2d(scene);
    let mut object = Object2D::new(&scene.gpu);
    object
        .memory_update_type(MemoryUpdateType::Dynamic)
        .paint_type(PaintType::Stroke { line_width: 4.0, joint_type, strip: true, dash })
        .shader(scene.shader);
    object.add_instance(Instance2D::default());

    scene.gpu.begin_frame();
    object.begin();
    object.vertex(Vertex::new_position_color(8.0, 32.0, 0.0, 1.0, 1.0, 1.0, 1.0));
    object.vertex(Vertex::new_position_color(56.0, 32.0, 0.0, 1.0, 1.0, 1.0, 1.0));
    object.end(&mut manager);
    scene.gpu.end_frame(&mut scene.resources, &[SurfaceDraw {
        surface: scene.surface,
        clear_color: Some(Color::BLACK),
        views: &[DrawView::new(&manager)],
        masks: &[],
    }], &mut [&mut manager])
    .unwrap();

    scene.gpu.read_pixels(scene.surface)
}

#[test]
fn stroke_draws_thick_line_with_caps() {
    let Some(mut scene) = scene(SHADER_2D) else { return };

    let butt = draw_stroke(&mut scene, JointType::Miter, None);
    // 太さ 4 なので y = 30〜33 の画素に入り、y = 35 には出ない
    assert_color(pixel(&butt, 32, 30), [255, 255, 255], "線の上側");
    assert_color(pixel(&butt, 32, 33), [255, 255, 255], "線の下側");
    assert_color(pixel(&butt, 32, 35), [0, 0, 0], "線の外");
    // 端を丸めなければ、始点より手前には出ない
    assert_color(pixel(&butt, 7, 32), [0, 0, 0], "始点の手前（丸めなし）");

    let round = draw_stroke(&mut scene, JointType::RoundStartEnd, None);
    // 半径 2 の丸めで、始点・終点の 1 画素外まで塗られる
    assert_color(pixel(&round, 7, 32), [255, 255, 255], "始点の手前（丸め）");
    assert_color(pixel(&round, 56, 32), [255, 255, 255], "終点の先（丸め）");
}

#[test]
fn stroke_draws_dashes() {
    let Some(mut scene) = scene(SHADER_2D) else { return };

    // 始点 x = 8 から、長さ 8 の線と 8 の隙間をくり返す：8〜16, 24〜32, 40〜48
    let pixels = draw_stroke(&mut scene, JointType::Miter, Some(Dash { length: 8.0, gap: 8.0, offset: 0.0 }));

    for (x, white) in [(12, true), (20, false), (28, true), (36, false), (44, true), (52, false)] {
        let expected = if white { [255, 255, 255] } else { [0, 0, 0] };
        assert_color(pixel(&pixels, x, 32), expected, &format!("x = {x}"));
    }
}

// ---- 形の区切り（§10）----

// 8〜24 と 40〜56 の正方形を、begin_shape() で区切った 2 つの形として Fill で描く
fn draw_two_squares(scene: &mut Scene) -> Vec<[u8; 4]> {
    let mut manager = manager_2d(scene);
    let mut object = Object2D::new(&scene.gpu);
    object.memory_update_type(MemoryUpdateType::Dynamic).paint_type(PaintType::Fill).shader(scene.shader);
    object.add_instance(Instance2D::default());

    scene.gpu.begin_frame();
    object.begin();
    for (i, left) in [8.0, 40.0].into_iter().enumerate() {
        if i == 1 {
            object.begin_shape();
        }
        for (x, y) in [(left, 24.0), (left + 16.0, 24.0), (left + 16.0, 40.0), (left, 40.0)] {
            object.vertex(Vertex::new_position_color(x, y, 0.0, 1.0, 1.0, 1.0, 1.0));
        }
    }
    object.end(&mut manager);
    scene.gpu.end_frame(&mut scene.resources, &[SurfaceDraw {
        surface: scene.surface,
        clear_color: Some(Color::BLACK),
        views: &[DrawView::new(&manager)],
        masks: &[],
    }], &mut [&mut manager])
    .unwrap();

    scene.gpu.read_pixels(scene.surface)
}

#[test]
fn begin_shape_draws_separate_shapes() {
    let Some(mut scene) = scene(SHADER_2D) else { return };

    let split = draw_two_squares(&mut scene);
    assert_color(pixel(&split, 16, 32), [255, 255, 255], "1 つ目の正方形");
    assert_color(pixel(&split, 48, 32), [255, 255, 255], "2 つ目の正方形");
    assert_color(pixel(&split, 32, 32), [0, 0, 0], "正方形の間");
}

#[test]
fn index_shape_and_fill_shape_are_both_drawn() {
    let Some(mut scene) = scene(SHADER_2D) else { return };
    let mut manager = manager_2d(&mut scene);
    let mut object = Object2D::new(&scene.gpu);
    object.memory_update_type(MemoryUpdateType::Static).paint_type(PaintType::Fill).shader(scene.shader).cull_mode(CullMode::None);
    object.add_instance(Instance2D::default());

    // 1 つ目の正方形は index() で、2 つ目は index() を呼ばずに Fill で描く（examples/test_points.rs と同じ形）
    scene.gpu.begin_frame();
    object.begin();
    for (x, y) in [(8.0, 24.0), (24.0, 24.0), (24.0, 40.0), (8.0, 40.0)] {
        object.vertex(Vertex::new_position_color(x, y, 0.0, 1.0, 1.0, 1.0, 1.0));
    }
    object.index(0).index(1).index(2).index(2).index(3).index(0);
    object.begin_shape();
    for (x, y) in [(40.0, 24.0), (56.0, 24.0), (56.0, 40.0), (40.0, 40.0)] {
        object.vertex(Vertex::new_position_color(x, y, 0.0, 1.0, 1.0, 1.0, 1.0));
    }
    object.end(&mut manager);
    scene.gpu.end_frame(&mut scene.resources, &[SurfaceDraw {
        surface: scene.surface,
        clear_color: Some(Color::BLACK),
        views: &[DrawView::new(&manager)],
        masks: &[],
    }], &mut [&mut manager])
    .unwrap();
    let pixels = scene.gpu.read_pixels(scene.surface);

    assert_color(pixel(&pixels, 16, 32), [255, 255, 255], "index() の正方形");
    assert_color(pixel(&pixels, 48, 32), [255, 255, 255], "Fill の正方形");
    assert_color(pixel(&pixels, 32, 32), [0, 0, 0], "正方形の間");
}

#[test]
fn stroke_object_draws_index_shape_and_line_shape() {
    let Some(mut scene) = scene(SHADER_2D) else { return };
    let mut manager = manager_2d(&mut scene);
    let mut object = Object2D::new(&scene.gpu);
    let stroke = PaintType::Stroke { line_width: 2.0, joint_type: JointType::Miter, strip: false, dash: None };
    object.memory_update_type(MemoryUpdateType::Static).paint_type(stroke).shader(scene.shader).cull_mode(CullMode::None);
    object.add_instance(Instance2D::default());

    // 1 つ目の正方形は index() で塗り、2 つ目は index() を呼ばずに線で描く（examples/test_points.rs と同じ形）
    scene.gpu.begin_frame();
    object.begin();
    for (x, y) in [(8.0, 24.0), (24.0, 24.0), (24.0, 40.0), (8.0, 40.0)] {
        object.vertex(Vertex::new_position_color(x, y, 0.0, 1.0, 1.0, 1.0, 1.0));
    }
    object.index(0).index(1).index(2).index(2).index(3).index(0);
    object.begin_shape();
    for (x, y) in [(36.0, 20.0), (56.0, 20.0), (56.0, 44.0), (36.0, 44.0)] {
        object.vertex(Vertex::new_position_color(x, y, 0.0, 1.0, 1.0, 1.0, 1.0));
    }
    object.end(&mut manager);
    scene.gpu.end_frame(&mut scene.resources, &[SurfaceDraw {
        surface: scene.surface,
        clear_color: Some(Color::BLACK),
        views: &[DrawView::new(&manager)],
        masks: &[],
    }], &mut [&mut manager])
    .unwrap();
    let pixels = scene.gpu.read_pixels(scene.surface);

    assert_color(pixel(&pixels, 16, 32), [255, 255, 255], "index() で塗った正方形");
    assert_color(pixel(&pixels, 36, 32), [255, 255, 255], "線の正方形の左の辺");
    assert_color(pixel(&pixels, 46, 20), [255, 255, 255], "線の正方形の上の辺");
    assert_color(pixel(&pixels, 46, 32), [0, 0, 0], "線の正方形の中");
}

// ---- 穴のある多角形（§10）----

// 16〜48 の白い正方形に、28〜36 の正方形の穴を空けて描く。cull_mode は既定（Back）
fn draw_with_hole(scene: &mut Scene, paint_type: PaintType) -> Vec<[u8; 4]> {
    let mut manager = manager_2d(scene);
    let mut object = Object2D::new(&scene.gpu);
    object.memory_update_type(MemoryUpdateType::Dynamic).paint_type(paint_type).shader(scene.shader);
    object.add_instance(Instance2D::default());

    scene.gpu.begin_frame();
    object.begin();
    for (x, y) in [(16.0, 16.0), (48.0, 16.0), (48.0, 48.0), (16.0, 48.0)] {
        object.vertex(Vertex::new_position_color(x, y, 0.0, 1.0, 1.0, 1.0, 1.0));
    }
    object.begin_hole();
    for (x, y) in [(28.0, 28.0), (36.0, 28.0), (36.0, 36.0), (28.0, 36.0)] {
        object.vertex(Vertex::new_position_color(x, y, 0.0, 1.0, 1.0, 1.0, 1.0));
    }
    object.end(&mut manager);
    scene.gpu.end_frame(&mut scene.resources, &[SurfaceDraw {
        surface: scene.surface,
        clear_color: Some(Color::BLACK),
        views: &[DrawView::new(&manager)],
        masks: &[],
    }], &mut [&mut manager])
    .unwrap();

    scene.gpu.read_pixels(scene.surface)
}

#[test]
fn polygon_hole_is_not_filled() {
    let Some(mut scene) = scene(SHADER_2D) else { return };
    let pixels = draw_with_hole(&mut scene, PaintType::Fill);

    assert_color(pixel(&pixels, 20, 20), [255, 255, 255], "穴の外");
    assert_color(pixel(&pixels, 44, 40), [255, 255, 255], "穴の外");
    assert_color(pixel(&pixels, 32, 32), [0, 0, 0], "穴の中");
    assert_color(pixel(&pixels, 8, 8), [0, 0, 0], "外周の外");
}

#[test]
fn stroke_outlines_holes() {
    let Some(mut scene) = scene(SHADER_2D) else { return };
    let stroke = PaintType::Stroke { line_width: 2.0, joint_type: JointType::Miter, strip: false, dash: None };
    let pixels = draw_with_hole(&mut scene, stroke);

    assert_color(pixel(&pixels, 16, 32), [255, 255, 255], "外周の線");
    assert_color(pixel(&pixels, 28, 32), [255, 255, 255], "穴の線");
    assert_color(pixel(&pixels, 22, 32), [0, 0, 0], "外周と穴の間");
    assert_color(pixel(&pixels, 32, 32), [0, 0, 0], "穴の中");
}

fn manager_2d(scene: &mut Scene) -> DrawManager2D {
    DrawManager2D::new(&mut scene.gpu, Camera2D { position: Vector2f::ZERO, rotation: 0.0, zoom: 1.0 }, VertexLayout::PositionColor)
}

// DrawManager の、そのフレームの描画の引数の instance_count
fn instance_counts(scene: &Scene, manager: &mut DrawManager2D) -> Vec<u32> {
    let resources = manager.core.single_resources();
    let count: u32 = resources.last_batches.iter().map(|&(_, n)| n).sum();
    let device = scene.gpu.device();
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: count as u64 * 20,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&Default::default());

    encoder.copy_buffer_to_buffer(&resources.args.buffer, 0, &readback, 0, count as u64 * 20);
    scene.gpu.queue().submit([encoder.finish()]);
    readback.map_async(wgpu::MapMode::Read, .., |result| result.unwrap());
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();

    let data = readback.get_mapped_range(..).unwrap();
    let words: &[u32] = bytemuck::cast_slice(&data);
    words.chunks(5).map(|args| args[1]).collect()
}

#[test]
fn draws_2d_square_at_top_left() {
    let Some(mut scene) = scene(SHADER_2D) else { return };
    let mut manager = manager_2d(&mut scene);
    let mut square = square_object_2d(&scene, Color::rgb(1.0, 0.0, 0.0), Vector2f::ZERO);

    let pixels = draw_2d(&mut scene, &mut manager, &mut [&mut square], 32.0);

    assert_color(pixel(&pixels, 8, 8), [255, 0, 0], "左上は赤");
    assert_color(pixel(&pixels, 48, 48), [0, 0, 0], "右下はクリアの色");
    // 同じ値なら次のフレームも同じに描ける（転送なし）
    let pixels = draw_2d(&mut scene, &mut manager, &mut [&mut square], 32.0);
    assert_color(pixel(&pixels, 8, 8), [255, 0, 0], "2 フレーム目も赤");
}

#[test]
fn layer_decides_2d_order() {
    let Some(mut scene) = scene(SHADER_2D) else { return };
    let mut manager = manager_2d(&mut scene);
    let mut red = square_object_2d(&scene, Color::rgb(1.0, 0.0, 0.0), Vector2f::ZERO);
    let mut blue = square_object_2d(&scene, Color::rgb(0.0, 0.0, 1.0), Vector2f::ZERO);

    // 後に end した blue が上に描かれる
    let pixels = draw_2d(&mut scene, &mut manager, &mut [&mut red, &mut blue], 32.0);
    assert_color(pixel(&pixels, 8, 8), [0, 0, 255], "end の順");

    // layer が大きい red が上に描かれる
    red.layer(1);
    let pixels = draw_2d(&mut scene, &mut manager, &mut [&mut red, &mut blue], 32.0);
    assert_color(pixel(&pixels, 8, 8), [255, 0, 0], "layer の順");
}

#[test]
fn removed_hidden_and_offscreen_instances_are_skipped() {
    let Some(mut scene) = scene(SHADER_2D) else { return };
    let mut manager = manager_2d(&mut scene);
    let mut object = square_object_2d(&scene, Color::rgb(1.0, 0.0, 0.0), Vector2f::ZERO);
    let right = object.add_instance(Instance2D { position: Vector2f::new(32.0, 0.0), color: Color::rgb(0.0, 1.0, 0.0), ..Instance2D::default() });
    let hidden = Instance2D { position: Vector2f::new(0.0, 32.0), visibility: Visibility::Hidden, ..Instance2D::default() };
    object.add_instance(hidden);
    // 視界の外
    object.add_instance(Instance2D { position: Vector2f::new(1000.0, 1000.0), ..Instance2D::default() });

    let pixels = draw_2d(&mut scene, &mut manager, &mut [&mut object], 32.0);
    assert_color(pixel(&pixels, 40, 8), [0, 255, 0], "右のインスタンス");
    assert_color(pixel(&pixels, 8, 40), [0, 0, 0], "非表示のインスタンス");
    // 4 つのうち、描くのは見えている 2 つだけ
    assert_eq!(instance_counts(&scene, &mut manager), vec![2]);

    object.remove_instance(right);
    let pixels = draw_2d(&mut scene, &mut manager, &mut [&mut object], 32.0);
    assert_color(pixel(&pixels, 40, 8), [0, 0, 0], "削除したインスタンス");
    assert_color(pixel(&pixels, 8, 8), [255, 0, 0], "残ったインスタンス");
}

#[test]
fn same_settings_are_batched() {
    let Some(mut scene) = scene(SHADER_2D) else { return };
    let mut manager = manager_2d(&mut scene);
    let mut objects: Vec<Object2D> =
        (0..5).map(|i| square_object_2d(&scene, Color::WHITE, Vector2f::new(i as f32 * 10.0, 0.0))).collect();
    let mut refs: Vec<&mut Object2D> = objects.iter_mut().collect();

    draw_2d(&mut scene, &mut manager, &mut refs, 8.0);

    // 5 つの Object が 1 回の multi_draw_indexed_indirect にまとまる
    assert_eq!(manager.core.single_resources().last_batches, vec![(0, 5)]);
    assert_eq!(scene.gpu.renderer().pipeline_count(), 1);
}

// ---- 3D ----

fn manager_3d(scene: &mut Scene) -> DrawManager3D {
    let camera = Camera3D {
        position: Vector3f::new(0.0, 0.0, 5.0),
        rotation: Quaternion::IDENTITY,
        projection_mode: ProjectionMode::Perspective,
        fov_y: 1.0,
        near: 0.1,
        far: 100.0,
    };

    DrawManager3D::new(&mut scene.gpu, camera, VertexLayout::PositionColor)
}

// 画面の中央を覆う、z の位置にある正方形
fn quad_3d(scene: &Scene, color: Color, z: f32, blend: Blend) -> Object3D {
    let mut object = Object3D::new(&scene.gpu);
    object
        .memory_update_type(MemoryUpdateType::Static)
        .paint_type(PaintType::Fill)
        .shader(scene.shader)
        .blend(blend)
        .cull_mode(CullMode::None);
    object.add_instance(Instance3D { transform: Matrix4f::from_translation(Vector3f::new(0.0, 0.0, z)), color, ..Instance3D::default() });
    object
}

fn draw_3d(scene: &mut Scene, manager: &mut DrawManager3D, objects: &mut [&mut Object3D]) -> Vec<[u8; 4]> {
    scene.gpu.begin_frame();

    for object in objects.iter_mut() {
        object.begin();
        for (x, y) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
            object.vertex(Vertex::new_position_color(x, y, 0.0, 1.0, 1.0, 1.0, 1.0));
        }
        object.end(manager);
    }

    scene.gpu.end_frame(&mut scene.resources, &[SurfaceDraw {
        surface: scene.surface,
        clear_color: Some(Color::BLACK),
        views: &[DrawView::new(&*manager)],
        masks: &[],
    }], &mut [manager])
    .unwrap();

    scene.gpu.read_pixels(scene.surface)
}

#[test]
fn opaque_3d_uses_depth() {
    let Some(mut scene) = scene(SHADER_3D) else { return };
    let mut manager = manager_3d(&mut scene);
    let mut near = quad_3d(&scene, Color::rgb(1.0, 0.0, 0.0), 0.0, Blend::Opaque);
    let mut far = quad_3d(&scene, Color::rgb(0.0, 0.0, 1.0), -1.0, Blend::Opaque);

    // 奥の物を後に描いても、手前の物が見える
    let pixels = draw_3d(&mut scene, &mut manager, &mut [&mut near, &mut far]);
    assert_color(pixel(&pixels, SIZE / 2, SIZE / 2), [255, 0, 0], "手前が見える");
}

#[test]
fn transparent_3d_is_sorted_across_objects() {
    let Some(mut scene) = scene(SHADER_3D) else { return };
    let mut manager = manager_3d(&mut scene);
    let mut near = quad_3d(&scene, Color::new(1.0, 0.0, 0.0, 0.5), 0.0, Blend::Alpha);
    let mut far = quad_3d(&scene, Color::new(0.0, 0.0, 1.0, 0.5), -1.0, Blend::Alpha);

    // end の順が逆でも、奥から手前へ重なる（手前の赤が上）
    let first = draw_3d(&mut scene, &mut manager, &mut [&mut near, &mut far]);
    let second = draw_3d(&mut scene, &mut manager, &mut [&mut far, &mut near]);
    let center = pixel(&first, SIZE / 2, SIZE / 2);

    assert_eq!(center, pixel(&second, SIZE / 2, SIZE / 2), "end の順によらない");
    // 線形で 赤 0.5、青 0.25（奥の青の上に手前の赤を半分重ねる）→ sRGB で約 (188, 0, 137)
    assert_color(center, [188, 0, 137], "奥から手前への重なり");
    // 2 つの Object の半透明は、インスタンスごとの引数（2 つ）を 1 回で描く
    assert_eq!(manager.core.single_resources().last_batches, vec![(0, 2)]);
}

#[test]
#[should_panic(expected = "登録解除済みの ShaderId")]
fn unregistered_shader_panics_at_end_frame() {
    let Some(mut scene) = scene(SHADER_2D) else { panic!("登録解除済みの ShaderId（GPU なし）") };
    let mut manager = manager_2d(&mut scene);
    let mut object = square_object_2d(&scene, Color::WHITE, Vector2f::ZERO);

    scene.resources.unregister_shader(scene.shader);
    draw_2d(&mut scene, &mut manager, &mut [&mut object], 8.0);
}

// ---- テクスチャアトラスと uniform（段階 7）----

const SHADER_TEXTURED: &str = "
@group(0) @binding(0) var<uniform> camera: Camera;
@group(0) @binding(1) var<storage, read> instances: array<Instance2D>;
@group(0) @binding(2) var<storage, read> instance_order: array<u32>;
@group(1) @binding(0) var atlas: texture_2d_array<f32>;
@group(1) @binding(1) var atlas_sampler: sampler;
@group(1) @binding(2) var<storage, read> texture_rects: array<TextureRect>;

struct VertexOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) @interpolate(flat) texture_slot: u32,
}

@vertex
fn vs(@location(0) position: vec3<f32>, @location(1) color: vec4<f32>, @location(2) uv: vec2<f32>, @builtin(instance_index) index: u32) -> VertexOut {
    let inst = instances[instance_order[index]];
    let world = position.xy * inst.scale + inst.position;
    return VertexOut(camera.view_projection * vec4(world, 0.0, 1.0), uv, inst.texture_slot);
}

@fragment
fn fs(in: VertexOut) -> @location(0) vec4<f32> {
    let t = texture_rects[in.texture_slot];
    return textureSampleLevel(atlas, atlas_sampler, t.rect.xy + in.uv * t.rect.zw, t.layer, 0.0);
}
";

const SHADER_UNIFORM: &str = "
struct Tint { color: vec4<f32> }

@group(0) @binding(0) var<uniform> camera: Camera;
@group(0) @binding(1) var<storage, read> instances: array<Instance2D>;
@group(0) @binding(2) var<storage, read> instance_order: array<u32>;
@group(2) @binding(0) var<storage, read> uniforms: array<Tint>;

struct VertexOut { @builtin(position) clip: vec4<f32>, @location(0) @interpolate(flat) uniform_index: u32 }

@vertex
fn vs(@location(0) position: vec3<f32>, @builtin(instance_index) index: u32) -> VertexOut {
    let inst = instances[instance_order[index]];
    let world = position.xy * inst.scale + inst.position;
    return VertexOut(camera.view_projection * vec4(world, 0.0, 1.0), inst.uniform_index);
}

@fragment
fn fs(in: VertexOut) -> @location(0) vec4<f32> { return uniforms[in.uniform_index].color; }
";

fn textured_square(scene: &Scene, position: Vector2f) -> Object2D {
    let mut object = Object2D::new(&scene.gpu);
    object.memory_update_type(MemoryUpdateType::Static).paint_type(PaintType::Fill).shader(scene.shader).cull_mode(CullMode::None);
    object.add_instance(Instance2D { position, ..Instance2D::default() });
    object
}

fn draw_textured(scene: &mut Scene, manager: &mut DrawManager2D, objects: &mut [&mut Object2D]) -> Vec<[u8; 4]> {
    scene.gpu.begin_frame();

    for object in objects.iter_mut() {
        object.begin();
        for (x, y, u, v) in [(0.0, 0.0, 0.0, 0.0), (32.0, 0.0, 1.0, 0.0), (32.0, 32.0, 1.0, 1.0), (0.0, 32.0, 0.0, 1.0)] {
            object.vertex(Vertex::new_position_color_uv(x, y, 0.0, 1.0, 1.0, 1.0, 1.0, u, v));
        }
        object.end(manager);
    }

    scene.gpu.end_frame(&mut scene.resources, &[SurfaceDraw {
        surface: scene.surface,
        clear_color: Some(Color::BLACK),
        views: &[DrawView::new(&*manager)],
        masks: &[],
    }], &mut [manager])
    .unwrap();

    scene.gpu.read_pixels(scene.surface)
}

fn manager_uv(scene: &mut Scene) -> DrawManager2D {
    DrawManager2D::new(&mut scene.gpu, Camera2D { position: Vector2f::ZERO, rotation: 0.0, zoom: 1.0 }, VertexLayout::PositionColorUv)
}

const QUADRANTS: [u8; 16] = [255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255];

#[test]
fn textured_sprite_and_missing_texture() {
    let Some(mut scene) = scene(SHADER_TEXTURED) else { return };
    let mut manager = manager_uv(&mut scene);
    // 2×2：左上 赤、右上 緑、左下 青、右下 白
    let texture = scene.resources.register_texture_rgba(2, 2, &QUADRANTS).unwrap();
    let mut sprite = textured_square(&scene, Vector2f::ZERO);
    let mut missing = textured_square(&scene, Vector2f::new(32.0, 32.0));
    sprite.texture(texture);

    let pixels = draw_textured(&mut scene, &mut manager, &mut [&mut sprite, &mut missing]);

    assert_color(pixel(&pixels, 8, 8), [255, 0, 0], "左上");
    assert_color(pixel(&pixels, 24, 8), [0, 255, 0], "右上");
    assert_color(pixel(&pixels, 8, 24), [0, 0, 255], "左下");
    assert_color(pixel(&pixels, 24, 24), [255, 255, 255], "右下");
    // texture() を呼ばなかった Object はピンク紫
    assert_color(pixel(&pixels, 48, 48), [255, 0, 255], "テクスチャ未指定");
}

// flush_resources：end_frame を待たずにテクスチャを GPU へ送り、ResourceManager の画像を捨てる。描かれる物は変わらない
#[test]
fn flushed_textures_are_uploaded_before_the_frame_ends() {
    let Some(mut scene) = scene(SHADER_TEXTURED) else { return };
    let mut manager = manager_uv(&mut scene);

    // 溜まっていない時に呼んでも何もしない
    scene.gpu.flush_resources(&mut scene.resources);

    let texture = scene.resources.register_texture_rgba(2, 2, &QUADRANTS).unwrap();
    assert!(scene.resources.holds_texture_data(texture));
    scene.gpu.flush_resources(&mut scene.resources);
    scene.gpu.flush_resources(&mut scene.resources);
    assert!(!scene.resources.holds_texture_data(texture), "送った後は画像を持たない");

    // 送った後の更新・解除も、続けて送れる
    let gone = scene.resources.register_texture_rgba(1, 1, &[0, 255, 255, 255]).unwrap();
    scene.gpu.flush_resources(&mut scene.resources);
    scene.resources.unregister_texture(gone);
    let reversed: Vec<u8> = QUADRANTS.chunks(4).rev().flatten().copied().collect();
    scene.resources.update_texture_rgba(texture, &reversed).unwrap();
    scene.resources.update_texture_rgba(texture, &QUADRANTS).unwrap();
    assert!(scene.resources.holds_texture_data(texture));
    scene.gpu.flush_resources(&mut scene.resources);
    assert!(!scene.resources.holds_texture_data(texture));

    let mut sprite = textured_square(&scene, Vector2f::ZERO);
    sprite.texture(texture);
    let pixels = draw_textured(&mut scene, &mut manager, &mut [&mut sprite]);

    assert_color(pixel(&pixels, 8, 8), [255, 0, 0], "左上");
    assert_color(pixel(&pixels, 24, 8), [0, 255, 0], "右上");
    assert_color(pixel(&pixels, 8, 24), [0, 0, 255], "左下");
    assert_color(pixel(&pixels, 24, 24), [255, 255, 255], "右下");
}

// ミップマップを作らないテクスチャは、小さくても 1 枚ずつ置き、画像は 1 段。描いた画素は、作る時と同じ（§11 ミップマップを作らないテクスチャ）
#[test]
fn textures_without_mipmaps_have_one_level_and_are_drawn_the_same() {
    use crate::resource::TextureOptions;

    let reversed: Vec<u8> = QUADRANTS.chunks(4).rev().flatten().copied().collect();
    let mut results = Vec::new();

    for mipmaps in [true, false] {
        let mut config = test_config();
        // 2×2 の絵は、いつもならアトラスに入る
        config.texture_atlas.separate = Some(crate::config::SeparateTextureConfig { min_pixels: 1 << 20, max_size: 256 });
        let levels = config.texture_atlas.mip_level_count;
        assert!(levels > 1, "試験の設定はミップマップありのはず");
        let Some(mut scene) = scene_with(SHADER_TEXTURED, config) else { return };
        let mut manager = manager_uv(&mut scene);
        let options = TextureOptions { mipmaps };
        let first = scene.resources.register_texture_rgba_with(2, 2, &QUADRANTS, options).unwrap();
        let second = scene.resources.register_texture_bgra_with(2, 2, &to_bgra(&reversed), options).unwrap();
        let mut sprites = [Vector2f::ZERO, Vector2f::new(32.0, 0.0)].map(|at| textured_square(&scene, at));
        for (sprite, texture) in sprites.iter_mut().zip([first, second]) {
            sprite.texture(texture);
        }
        let mut draw = |scene: &mut Scene| {
            let [a, b] = &mut sprites;
            draw_textured(scene, &mut manager, &mut [a, b])
        };

        results.push(draw(&mut scene));
        let atlas = scene.gpu.renderer().atlas();
        for texture in [first, second] {
            assert_eq!(atlas.separate_levels(texture.slot()), (!mipmaps).then_some(1));
        }

        // 中身を替えても、段は増えない
        scene.resources.update_texture_bgra(first, &to_bgra(&reversed)).unwrap();
        scene.resources.update_texture_rgba(second, &QUADRANTS).unwrap();
        results.push(draw(&mut scene));
        assert_eq!(scene.gpu.renderer().atlas().separate_levels(first.slot()), (!mipmaps).then_some(1));
    }

    let (with, without) = results.split_at(2);
    assert!(with == without, "ミップマップを作らないと画素が変わりました");
    assert_color(pixel(&with[0], 8, 8), [255, 0, 0], "初めの左上");
    assert_color(pixel(&with[1], 8, 8), [255, 255, 255], "替えた後の左上");
}

// 1 枚ずつ置いたテクスチャも、アトラスに詰めた時と同じ画素になる（§11 1 枚ずつ置くテクスチャ）
#[test]
fn separate_textures_are_drawn_like_atlas_textures() {
    let reversed: Vec<u8> = QUADRANTS.chunks(4).rev().flatten().copied().collect();
    let mut results = Vec::new();

    // 2×2 の絵が、アトラスに入る設定と 1 枚ずつになる設定
    for separate in [None, Some(crate::config::SeparateTextureConfig { min_pixels: 4, max_size: 256 })] {
        let mut config = test_config();
        config.texture_atlas.separate = separate;
        let Some(mut scene) = scene_with(SHADER_TEXTURED, config) else { return };
        let mut manager = manager_uv(&mut scene);
        let first = scene.resources.register_texture_rgba(2, 2, &QUADRANTS).unwrap();
        let second = scene.resources.register_texture_bgra(2, 2, &to_bgra(&reversed)).unwrap();
        // 1 画素はどちらでもアトラスに入る
        let small = scene.resources.register_texture_rgba(1, 1, &[0, 255, 255, 255]).unwrap();
        let mut sprites = [Vector2f::ZERO, Vector2f::new(32.0, 0.0), Vector2f::new(0.0, 32.0)].map(|at| textured_square(&scene, at));
        for (sprite, texture) in sprites.iter_mut().zip([first, second, small]) {
            sprite.texture(texture);
        }
        let mut draw = |scene: &mut Scene| {
            let [a, b, c] = &mut sprites;
            draw_textured(scene, &mut manager, &mut [a, b, c])
        };

        results.push(draw(&mut scene));
        let atlas = scene.gpu.renderer().atlas();
        assert_eq!(atlas.separate_view(first.slot()).is_some(), separate.is_some());
        assert!(atlas.separate_view(small.slot()).is_none());

        // 中身を替える
        scene.resources.update_texture_rgba(first, &reversed).unwrap();
        scene.resources.update_texture_bgra(second, &to_bgra(&QUADRANTS)).unwrap();
        results.push(draw(&mut scene));

        // 解除したら画像も手放し、同じ番号を小さい絵が使っても前の画像を読まない
        scene.resources.unregister_texture(first);
        let reused = scene.resources.register_texture_rgba(1, 1, &[255, 255, 0, 255]).unwrap();
        assert_eq!(reused.slot(), first.slot());
        sprites[0].texture(reused);
        let [a, b, c] = &mut sprites;
        results.push(draw_textured(&mut scene, &mut manager, &mut [a, b, c]));
        assert!(scene.gpu.renderer().atlas().separate_view(reused.slot()).is_none());
    }

    let (packed, separate) = results.split_at(3);
    assert!(packed == separate, "1 枚ずつ置くと画素が変わりました");
    assert_color(pixel(&packed[0], 8, 8), [255, 0, 0], "初めの左上");
    assert_color(pixel(&packed[0], 40, 8), [255, 255, 255], "2 枚目の左上");
    assert_color(pixel(&packed[0], 8, 40), [0, 255, 255], "小さい絵");
    assert_color(pixel(&packed[1], 8, 8), [255, 255, 255], "替えた後の左上");
    assert_color(pixel(&packed[2], 8, 8), [255, 255, 0], "番号を使い直した絵");
}

// 1 色だけの BC1 の箱（565 の色。透明なし）
fn bc1_block(color: u16) -> [u8; 8] {
    let [low, high] = color.to_le_bytes();
    // 番号は全部 0 で、1 つ目の色を指す
    [low, high, 0, 0, 0, 0, 0, 0]
}

const BC1_RED: u16 = 0xF800;
const BC1_GREEN: u16 = 0x07E0;
const BC1_BLUE: u16 = 0x001F;
const BC1_WHITE: u16 = 0xFFFF;
const BC1_CYAN: u16 = 0x07FF;

// 圧縮したままの絵が、解いてから登録した絵と同じ画素で描けるか。見せる大きさの外（箱の並びの余り）は描かれないか
#[test]
fn compressed_texture_is_drawn_like_raw_pixels() {
    use crate::resource::{CompressedFormat, CompressedImage};
    // separate の有無によらず使える
    for separate in [None, Some(crate::config::SeparateTextureConfig { min_pixels: 1 << 20, max_size: 256 })] {
        let mut config = test_config();
        config.texture_atlas.separate = separate;
        let Some(mut scene) = scene_with(SHADER_TEXTURED, config) else { return };
        if !scene.gpu.supports_compressed_textures() {
            eprintln!("BC の圧縮がない GPU なので飛ばします");
            return;
        }
        let mut manager = manager_uv(&mut scene);
        // 8×8 の 4 色（箱 2×2）の右と下に、見せない水色の箱を足した 12×12
        let blocks = [BC1_RED, BC1_GREEN, BC1_CYAN, BC1_BLUE, BC1_WHITE, BC1_CYAN, BC1_CYAN, BC1_CYAN, BC1_CYAN].map(bc1_block).concat();
        let image = CompressedImage { format: CompressedFormat::Bc1, width: 8, height: 8, sheet_width: 12, sheet_height: 12, levels: &[&blocks] };
        let packed = scene.resources.register_texture_compressed(image).unwrap();
        let raw: Vec<u8> = (0..64).flat_map(|i| QUADRANTS[(i / 8 / 4 * 2 + i % 8 / 4) * 4..][..4].to_vec()).collect();
        let raw = scene.resources.register_texture_rgba(8, 8, &raw).unwrap();
        assert_eq!(scene.resources.texture_size(packed), (8, 8));

        let mut results = [packed, raw].map(|texture| {
            let mut sprite = textured_square(&scene, Vector2f::ZERO);
            sprite.texture(texture);
            draw_textured(&mut scene, &mut manager, &mut [&mut sprite])
        });
        assert_color(pixel(&results[0], 8, 8), [255, 0, 0], "左上");
        assert_color(pixel(&results[0], 31, 31), [255, 255, 255], "右下の端");
        let [packed_pixels, raw_pixels] = &mut results;
        assert!(packed_pixels == raw_pixels, "圧縮した絵の画素が違います");

        // 中身は替えられない。解除したら画像を手放す
        assert!(matches!(scene.resources.update_texture_rgba(packed, &[0; 256]), Err(crate::error::LonasError::CompressedTextureUpdate)));
        assert!(scene.gpu.renderer().atlas().separate_view(packed.slot()).is_some());
        scene.resources.unregister_texture(packed);
        scene.gpu.flush_resources(&mut scene.resources);
        assert!(scene.gpu.renderer().atlas().separate_view(packed.slot()).is_none());

        // 大きすぎる物は Err
        let max = separate.map_or(scene.gpu.config().texture_atlas.size, |separate| separate.max_size);
        let large = CompressedImage { sheet_width: max + 4, ..image };
        assert!(matches!(scene.resources.register_texture_compressed(large), Err(crate::error::LonasError::TextureTooLarge { .. })));
    }
}

// 小さく描いた時は、渡したミップマップの段を読む。どの形式でも、1 色の箱を置ける
#[test]
fn compressed_texture_uses_given_mipmaps_and_every_format() {
    use crate::resource::{CompressedFormat, CompressedImage};
    // 段を GPU に選ばせる
    let shader = SHADER_TEXTURED.replace("textureSampleLevel(", "textureSample(").replace("t.layer, 0.0)", "t.layer)");
    let mut config = test_config();
    config.texture_atlas.filter = crate::config::FilterMode::Linear;
    config.texture_atlas.mip_level_count = 4;
    let Some(mut scene) = scene_with(&shader, config) else { return };
    if !scene.gpu.supports_compressed_textures() {
        return;
    }
    let mut manager = manager_uv(&mut scene);
    // 128×128 を 32×32 に描く：2 段目（32×32）を読む。段ごとに色を変えておく
    let sheet = 128u32;
    let level = |level: u32, color| bc1_block(color).repeat((sheet >> level).div_ceil(4).pow(2) as usize);
    let levels = [level(0, BC1_RED), level(1, BC1_GREEN), level(2, BC1_BLUE), level(3, BC1_WHITE)];
    let levels: Vec<&[u8]> = levels.iter().map(Vec::as_slice).collect();
    let image = CompressedImage { format: CompressedFormat::Bc1, width: sheet, height: sheet, sheet_width: sheet, sheet_height: sheet, levels: &levels };
    let texture = scene.resources.register_texture_compressed(image).unwrap();
    let mut sprite = textured_square(&scene, Vector2f::ZERO);
    sprite.texture(texture);
    let pixels = draw_textured(&mut scene, &mut manager, &mut [&mut sprite]);
    assert_color(pixel(&pixels, 16, 16), [0, 0, 255], "2 段目");
    assert_eq!(scene.gpu.renderer().atlas().separate_levels(texture.slot()), Some(4));

    // BC2・BC3 は、不透明の 8 バイトの後に BC1 と同じ色の 8 バイト。BC7 は、mode 5 の 1 色（7 ビットの色・8 ビットの透明）
    let red = bc1_block(BC1_RED);
    let bc2 = [[0xFF; 8], red].concat();
    let bc3 = [[0xFF, 0xFF, 0, 0, 0, 0, 0, 0], red].concat();
    // mode 5：初めの 6 ビットが 100000（下の桁から）、回転 2 ビット、R0 R1 G0 G1 B0 B1（7 ビットずつ）、A0 A1（8 ビットずつ）
    let bc7 = ((1u128 << 5) | (0x7F << 8) | (0x7F << 15) | (0xFFFF << 50)).to_le_bytes().to_vec();
    for (format, block) in [(CompressedFormat::Bc2, bc2), (CompressedFormat::Bc3, bc3), (CompressedFormat::Bc7, bc7)] {
        let image = CompressedImage { format, width: 4, height: 4, sheet_width: 4, sheet_height: 4, levels: &[&block] };
        let texture = scene.resources.register_texture_compressed(image).unwrap();
        sprite.texture(texture);
        let pixels = draw_textured(&mut scene, &mut manager, &mut [&mut sprite]);
        assert_color(pixel(&pixels, 16, 16), [255, 0, 0], &format!("{format:?}"));
    }
}

#[test]
#[should_panic(expected = "4 の倍数")]
fn compressed_texture_sheet_must_be_whole_blocks() {
    use crate::resource::{CompressedFormat, CompressedImage};
    let mut resources = ResourceManager::new(resource_config());
    let block = bc1_block(BC1_RED);
    let _ = resources.register_texture_compressed(CompressedImage { format: CompressedFormat::Bc1, width: 3, height: 3, sheet_width: 3, sheet_height: 4, levels: &[&block] });
}

// update_texture_rgba：同じ場所に新しい中身を書き、次の end_frame から新しい中身で描く
#[test]
fn updated_texture_is_drawn_with_new_contents() {
    let Some(mut scene) = scene(SHADER_TEXTURED) else { return };
    let mut manager = manager_uv(&mut scene);
    let texture = scene.resources.register_texture_rgba(2, 2, &QUADRANTS).unwrap();
    let other = scene.resources.register_texture_rgba(2, 2, &QUADRANTS).unwrap();
    let mut sprite = textured_square(&scene, Vector2f::ZERO);
    let mut neighbor = textured_square(&scene, Vector2f::new(32.0, 32.0));
    sprite.texture(texture);
    neighbor.texture(other);
    draw_textured(&mut scene, &mut manager, &mut [&mut sprite, &mut neighbor]);
    let placement = scene.gpu.renderer().atlas().placement(texture.slot());

    // 4 つの色を逆の順に
    let reversed: Vec<u8> = QUADRANTS.chunks(4).rev().flatten().copied().collect();
    scene.resources.update_texture_rgba(texture, &reversed).unwrap();
    assert!(scene.resources.update_texture_rgba(texture, &[0; 4]).is_err());
    let pixels = draw_textured(&mut scene, &mut manager, &mut [&mut sprite, &mut neighbor]);

    assert_eq!(scene.gpu.renderer().atlas().placement(texture.slot()), placement);
    assert_color(pixel(&pixels, 8, 8), [255, 255, 255], "替えた後の左上");
    assert_color(pixel(&pixels, 24, 8), [0, 0, 255], "替えた後の右上");
    assert_color(pixel(&pixels, 8, 24), [0, 255, 0], "替えた後の左下");
    assert_color(pixel(&pixels, 24, 24), [255, 0, 0], "替えた後の右下");
    // 隣のテクスチャはそのまま
    assert_color(pixel(&pixels, 40, 40), [255, 0, 0], "隣の左上");
    assert_color(pixel(&pixels, 56, 56), [255, 255, 255], "隣の右下");
}

// keep したフレームも、前に end した時と同じ画素になる（§2 前のフレームのまま描く）
#[test]
fn kept_object_is_drawn_as_before() {
    let Some(mut scene) = scene(SHADER_2D) else { return };
    let mut manager = DrawManager2D::new(&mut scene.gpu, Camera2D { position: Vector2f::ZERO, rotation: 0.0, zoom: 1.0 }, VertexLayout::PositionColor);
    let mut object = square_object_2d(&scene, Color::new(1.0, 0.0, 0.0, 1.0), Vector2f::new(8.0, 8.0));
    let before = draw_2d(&mut scene, &mut manager, &mut [&mut object], 16.0);

    for _ in 0..2 {
        scene.gpu.begin_frame();
        object.keep(&mut manager);
        scene.gpu.end_frame(&mut scene.resources, &[SurfaceDraw {
            surface: scene.surface,
            clear_color: Some(Color::BLACK),
            views: &[DrawView::new(&manager)],
            masks: &[],
        }], &mut [&mut manager])
        .unwrap();

        assert!(scene.gpu.read_pixels(scene.surface) == before);
    }

    assert_color(pixel(&before, 16, 16), [255, 0, 0], "四角の中");
    assert_color(pixel(&before, 40, 40), [0, 0, 0], "四角の外");
}

#[test]
fn atlas_grows_layers_and_keeps_contents() {
    let mut config = test_config();
    config.texture_atlas.size = 64;
    config.texture_atlas.padding = 0;
    config.texture_atlas.mip_level_count = 1;
    config.texture_atlas.initial_layers = 1;
    config.texture_atlas.max_layers = 4;
    let texture_atlas = config.texture_atlas;

    let Ok(mut gpu) = GpuContext::new_headless(config) else { return };
    let surface = gpu.add_offscreen(SIZE, SIZE);
    let mut resources = ResourceManager::new(ResourceConfig { texture_atlas, ..ResourceConfig::for_tests() });
    let shader = resources.register_shader(&format!("{STRUCTS}{SHADER_TEXTURED}")).unwrap();
    let mut scene = Scene { gpu, surface, resources, shader };
    let mut manager = manager_uv(&mut scene);
    let first = scene.resources.register_texture_rgba(2, 2, &QUADRANTS).unwrap();
    let mut sprite = textured_square(&scene, Vector2f::ZERO);
    sprite.texture(first);
    draw_textured(&mut scene, &mut manager, &mut [&mut sprite]);

    // 1 レイヤーに 48×48 は 1 つしか入らないため、レイヤーが増える
    let big = vec![255; 48 * 48 * 4];
    for _ in 0..3 {
        scene.resources.register_texture_rgba(48, 48, &big).unwrap();
    }

    let pixels = draw_textured(&mut scene, &mut manager, &mut [&mut sprite]);
    assert!(scene.gpu.renderer().atlas().layer_count() >= 3);
    // レイヤーを増やすときにコピーしたため、最初のテクスチャもそのまま
    assert_color(pixel(&pixels, 8, 8), [255, 0, 0], "コピー後の左上");
    assert_color(pixel(&pixels, 24, 24), [255, 255, 255], "コピー後の右下");
}

#[test]
fn full_atlas_is_error_and_freed_space_is_reused() {
    let mut config = test_config();
    config.texture_atlas.size = 64;
    config.texture_atlas.padding = 0;
    config.texture_atlas.mip_level_count = 1;
    config.texture_atlas.initial_layers = 1;
    config.texture_atlas.max_layers = 2;
    let texture_atlas = config.texture_atlas;

    let Ok(mut gpu) = GpuContext::new_headless(config) else { return };
    let surface = gpu.add_offscreen(SIZE, SIZE);
    let mut resources = ResourceManager::new(ResourceConfig { texture_atlas, ..ResourceConfig::for_tests() });
    let shader = resources.register_shader(&format!("{STRUCTS}{SHADER_TEXTURED}")).unwrap();
    let mut scene = Scene { gpu, surface, resources, shader };
    let mut manager = manager_uv(&mut scene);

    // 1 レイヤーに 48×48 は 1 つ（番号 0 の 1 画素の隣には入らない）。2 レイヤーで満ちる
    let big = vec![255; 48 * 48 * 4];
    let first = scene.resources.register_texture_rgba(48, 48, &big).unwrap();
    scene.resources.register_texture_rgba(48, 48, &big).unwrap();
    assert!(matches!(
        scene.resources.register_texture_rgba(48, 48, &big),
        Err(crate::error::LonasError::TextureAtlasFull { width: 48, height: 48 }),
    ));

    // 1 レイヤーより大きい画像
    assert!(matches!(
        scene.resources.register_texture_rgba(65, 1, &vec![0; 65 * 4]),
        Err(crate::error::LonasError::TextureTooLarge { width: 65, height: 1, max: 64 }),
    ));

    // 解除した場所に次の画像が入り、GPU でもそこに描かれる
    scene.resources.unregister_texture(first);
    let quadrants = scene.resources.register_texture_rgba(2, 2, &QUADRANTS).unwrap();
    let mut sprite = textured_square(&scene, Vector2f::ZERO);
    sprite.texture(quadrants);

    let pixels = draw_textured(&mut scene, &mut manager, &mut [&mut sprite]);
    assert_eq!(scene.gpu.renderer().atlas().layer_count(), 2);
    assert_color(pixel(&pixels, 8, 8), [255, 0, 0], "左上");
    assert_color(pixel(&pixels, 24, 24), [255, 255, 255], "右下");
}

#[test]
#[should_panic(expected = "ResourceConfig::texture_atlas")]
fn texture_atlas_config_mismatch_panics() {
    let Some(mut scene) = scene(SHADER_2D) else { panic!("ResourceConfig::texture_atlas（GPU がないため飛ばします）") };
    let mut config = resource_config();
    config.texture_atlas.max_layers += 1;
    scene.resources = ResourceManager::new(config);
    scene.gpu.begin_frame();
    let _ = scene.gpu.end_frame(&mut scene.resources, &[], &mut []);
}

#[test]
fn mipmaps_average_the_level_above() {
    let Some(mut scene) = scene(SHADER_TEXTURED) else { return };
    let mut manager = manager_uv(&mut scene);
    // 縦縞（赤と青が 1 画素ごと）。1 段下では平均の紫になる
    let stripes: Vec<u8> = (0..8 * 8).flat_map(|i| if i % 2 == 0 { [255, 0, 0, 255] } else { [0, 0, 255, 255] }).collect();
    let texture = scene.resources.register_texture_rgba(8, 8, &stripes).unwrap();
    draw_textured(&mut scene, &mut manager, &mut []);

    let placement = scene.gpu.renderer().atlas().placement(texture.slot()).unwrap();
    let atlas = scene.gpu.renderer().atlas().texture();
    let device = scene.gpu.device();
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: 256,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&Default::default());

    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: atlas,
            mip_level: 1,
            origin: wgpu::Origin3d { x: (placement.inner_x >> 1) + 1, y: (placement.inner_y >> 1) + 1, z: placement.layer },
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo { buffer: &readback, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: None } },
        wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
    );
    scene.gpu.queue().submit([encoder.finish()]);
    readback.map_async(wgpu::MapMode::Read, .., |result| result.unwrap());
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();

    let data = readback.get_mapped_range(..).unwrap();
    // 線形で 0.5 ずつ混ぜた色を sRGB にすると約 188
    assert_color([data[0], data[1], data[2], data[3]], [188, 0, 188], "ミップマップの 1 段目");
}

#[repr(C)]
#[derive(Copy, Clone, bytemuck::Pod, bytemuck::Zeroable)]
struct Tint {
    color: [f32; 4],
}

fn uniform_square(scene: &Scene, position: Vector2f, color: [f32; 4]) -> Object2D {
    let mut object = Object2D::new(&scene.gpu);
    object.memory_update_type(MemoryUpdateType::Static).paint_type(PaintType::Fill).shader(scene.shader).cull_mode(CullMode::None);
    object.uniform(&Tint { color });
    object.add_instance(Instance2D { position, ..Instance2D::default() });
    object
}

#[test]
fn uniforms_are_per_object_and_batched() {
    let Some(mut scene) = scene(SHADER_UNIFORM) else { return };
    let mut manager = manager_2d(&mut scene);
    let mut red = uniform_square(&scene, Vector2f::ZERO, [1.0, 0.0, 0.0, 1.0]);
    let mut blue = uniform_square(&scene, Vector2f::new(32.0, 0.0), [0.0, 0.0, 1.0, 1.0]);

    let pixels = draw_2d(&mut scene, &mut manager, &mut [&mut red, &mut blue], 32.0);
    assert_color(pixel(&pixels, 8, 8), [255, 0, 0], "赤の uniform");
    assert_color(pixel(&pixels, 40, 8), [0, 0, 255], "青の uniform");
    // uniform が違っても、同じシェーダーなら 1 回の DrawCall にまとまる
    assert_eq!(manager.core.single_resources().last_batches, vec![(0, 2)]);

    // 値を変えた Object だけ見た目が変わる
    red.uniform(&Tint { color: [0.0, 1.0, 0.0, 1.0] });
    let pixels = draw_2d(&mut scene, &mut manager, &mut [&mut red, &mut blue], 32.0);
    assert_color(pixel(&pixels, 8, 8), [0, 255, 0], "変えた uniform");
    assert_color(pixel(&pixels, 40, 8), [0, 0, 255], "変えていない uniform");
}

#[test]
#[should_panic(expected = "uniform の要素の大きさ")]
fn uniform_size_mismatch_panics() {
    let Some(mut scene) = scene(SHADER_UNIFORM) else { panic!("uniform の要素の大きさ（GPU なし）") };
    let mut manager = manager_2d(&mut scene);
    let mut object = square_object_2d(&scene, Color::WHITE, Vector2f::ZERO);
    // シェーダーの Tint は 16 バイト
    object.uniform(&[1.0f32, 2.0]);

    draw_2d(&mut scene, &mut manager, &mut [&mut object], 8.0);
}

// ---- アンチエイリアス（段階 8）----

use crate::config::AntiAliasing;

// 斜めの辺を持つ白い三角形を描き、輪郭で中間の色になった画素の数を返す
fn partial_pixels(scene: &mut Scene, manager: &mut DrawManager2D, object: &mut Object2D) -> usize {
    scene.gpu.begin_frame();
    object.begin();
    object.vertex(Vertex::new_position_color(0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0));
    object.vertex(Vertex::new_position_color(SIZE as f32, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0));
    object.vertex(Vertex::new_position_color(0.0, SIZE as f32 * 0.7, 0.0, 1.0, 1.0, 1.0, 1.0));
    object.end(manager);
    scene.gpu.end_frame(&mut scene.resources, &[SurfaceDraw {
        surface: scene.surface,
        clear_color: Some(Color::BLACK),
        views: &[DrawView::new(&*manager)],
        masks: &[],
    }], &mut [manager])
    .unwrap();

    // 履歴を 95% 使うフレームでは白や黒に近い値になるため、ほぼ白・黒も数える
    scene.gpu.read_pixels(scene.surface).iter().filter(|p| p[0] > 2 && p[0] < 253).count()
}

fn edge_scene() -> Option<(Scene, DrawManager2D, Object2D)> {
    let mut scene = scene(SHADER_2D)?;
    let manager = manager_2d(&mut scene);
    let mut object = Object2D::new(&scene.gpu);
    object.memory_update_type(MemoryUpdateType::Static).paint_type(PaintType::Fill).shader(scene.shader).cull_mode(CullMode::None);
    object.add_instance(Instance2D::default());

    Some((scene, manager, object))
}

#[test]
fn each_anti_aliasing_smooths_edges() {
    let Some((mut scene, mut manager, mut object)) = edge_scene() else { return };

    // アンチエイリアスなしでは、輪郭は白か黒のどちらか
    assert_eq!(partial_pixels(&mut scene, &mut manager, &mut object), 0, "None");

    for mode in [AntiAliasing::Msaa { sample_count: 4 }, AntiAliasing::Fxaa, AntiAliasing::Taa] {
        // 実行中に切り替える。反映は次の begin_frame（§11 実行中の切り替え）
        scene.gpu.set_anti_aliasing(scene.surface, mode).unwrap();

        // TAA は履歴が貯まるまで数フレームかかる
        let mut count = 0;
        for _ in 0..8 {
            count = partial_pixels(&mut scene, &mut manager, &mut object);
        }

        assert!(count > 20, "{mode:?} で輪郭がなめらかになっていません（{count} 画素）");
    }

    // なしに戻すと、また白か黒になる
    scene.gpu.set_anti_aliasing(scene.surface, AntiAliasing::None).unwrap();
    assert_eq!(partial_pixels(&mut scene, &mut manager, &mut object), 0, "None に戻した後");
}

#[test]
fn taa_history_is_discarded_on_cut() {
    let Some((mut scene, mut manager, mut object)) = edge_scene() else { return };

    scene.gpu.set_anti_aliasing(scene.surface, AntiAliasing::Taa).unwrap();
    for _ in 0..8 {
        partial_pixels(&mut scene, &mut manager, &mut object);
    }

    // カメラのカット：そのフレームは履歴を使わず、ずらしたカメラの 1 枚だけになる（輪郭は白か黒）
    scene.gpu.invalidate_history(scene.surface);
    assert_eq!(partial_pixels(&mut scene, &mut manager, &mut object), 0, "カットの直後");
    // 次のフレームからまた混ぜる
    assert!(partial_pixels(&mut scene, &mut manager, &mut object) > 0, "カットの次のフレーム");
}

// set_anti_aliasing が通した数は、本当に描けて、数が多いほど輪郭の段が増えるか
// 使えない数のアダプターでは Err になり、エラーの supported にも入らない
#[test]
fn every_accepted_sample_count_draws() {
    let Some((mut scene, mut manager, mut object)) = edge_scene() else { return };

    for sample_count in [2, 4, 8, 16] {
        match scene.gpu.set_anti_aliasing(scene.surface, AntiAliasing::Msaa { sample_count }) {
            Ok(()) => {
                let count = partial_pixels(&mut scene, &mut manager, &mut object);
                assert!(count > 10, "{sample_count} サンプルで輪郭がなめらかになっていません（{count} 画素）");
            }
            Err(crate::error::LonasError::UnsupportedSampleCount { supported, .. }) => {
                assert_ne!(sample_count, 4, "4 は必ず使える");
                assert!(!supported.contains(&sample_count));
            }
            Err(error) => panic!("{error}"),
        }
    }
}

#[test]
fn unsupported_sample_count_is_error() {
    let Some((mut scene, _, _)) = edge_scene() else { return };

    assert!(matches!(
        scene.gpu.set_anti_aliasing(scene.surface, AntiAliasing::Msaa { sample_count: 3 }),
        Err(crate::error::LonasError::UnsupportedSampleCount { requested: 3, .. }),
    ));
}

// ---- 同じ DrawManager* を複数のサーフェスに描く（§11）----

// 赤の正方形（ワールドの 0〜16）と緑の正方形（64〜80）を持つ Object2D
fn red_and_green(scene: &Scene) -> Object2D {
    let mut object = square_object_2d(scene, Color::rgb(1.0, 0.0, 0.0), Vector2f::ZERO);
    object.add_instance(Instance2D { position: Vector2f::new(64.0, 0.0), color: Color::rgb(0.0, 1.0, 0.0), ..Instance2D::default() });
    object
}

// object を 1 回だけ end し、views の各サーフェスに描く。各サーフェスの画素と、ヒープへのコピー（Write）の数を返す
fn draw_views(scene: &mut Scene, manager: &mut DrawManager2D, object: &mut Object2D, views: &[(SurfaceId, DrawView)]) -> (Vec<Vec<[u8; 4]>>, u64, u64) {
    scene.gpu.begin_frame();
    object.begin();
    square_2d(object, 16.0);
    object.end(manager);

    let requested = manager.core.heap_requests.iter().filter(|request| matches!(request, crate::draw::HeapRequest::Write { .. })).count() as u64;
    let before = scene.gpu.heap().copied_writes;
    let draws: Vec<SurfaceDraw<'_>> = views
        .iter()
        .map(|(surface, view)| SurfaceDraw { surface: *surface, clear_color: Some(Color::BLACK), views: std::slice::from_ref(view), masks: &[] })
        .collect();

    scene.gpu.end_frame(&mut scene.resources, &draws, &mut [manager]).unwrap();

    let copied = scene.gpu.heap().copied_writes - before;
    let pixels = views.iter().map(|(surface, _)| scene.gpu.read_pixels(*surface)).collect();
    (pixels, requested, copied)
}

fn camera_at(x: f32) -> Camera2D {
    Camera2D { position: Vector2f::new(x, 0.0), rotation: 0.0, zoom: 1.0 }
}

#[test]
fn one_manager_draws_to_two_surfaces_with_different_cameras() {
    let Some(mut scene) = scene(SHADER_2D) else { return };
    let second = scene.gpu.add_offscreen(SIZE, SIZE);
    let mut manager = manager_2d(&mut scene);
    let mut object = red_and_green(&scene);
    let id = manager.default_camera_id();
    let views = [(scene.surface, DrawView::new(&manager)), (second, manager.view().camera(id, camera_at(64.0)).into())];

    for frame in 0..2 {
        let (pixels, requested, copied) = draw_views(&mut scene, &mut manager, &mut object, &views);

        assert_color(pixel(&pixels[0], 8, 8), [255, 0, 0], "1 枚目は DrawManager のカメラ（赤が左上）");
        assert_color(pixel(&pixels[1], 8, 8), [0, 255, 0], "2 枚目は差し替えたカメラ（緑が左上）");
        // ヒープへの転送は、サーフェスの数によらず要求の数だけ（1 回ずつ）
        assert_eq!(copied, requested, "{frame} フレーム目の転送");
        if frame == 0 {
            assert!(requested > 0, "初回は転送がある");
        }
    }

    // DrawManager のカメラは変わらない。カメラ・引数などのバッファはサーフェスごと
    assert_eq!(*manager.camera(id), camera_at(0.0));
    assert_eq!(manager.core.resources.len(), 2);
    let cameras: Vec<&Vec<u8>> = manager.core.resources.values().map(|(resources, _)| &resources.last_camera_bytes).collect();
    assert_ne!(cameras[0], cameras[1], "前のフレームのカメラ（TAA）はサーフェスごと");
}

#[test]
fn uniforms_reach_both_surfaces() {
    let Some(mut scene) = scene(SHADER_UNIFORM) else { return };
    let second = scene.gpu.add_offscreen(SIZE, SIZE);
    let mut manager = manager_2d(&mut scene);
    let mut object = uniform_square(&scene, Vector2f::ZERO, [0.0, 0.0, 1.0, 1.0]);
    let id = manager.default_camera_id();
    let views = [(scene.surface, DrawView::new(&manager)), (second, manager.view().camera(id, camera_at(-32.0)).into())];

    let (pixels, _, _) = draw_views(&mut scene, &mut manager, &mut object, &views);

    assert_color(pixel(&pixels[0], 8, 8), [0, 0, 255], "1 枚目");
    assert_color(pixel(&pixels[1], 40, 8), [0, 0, 255], "2 枚目は右へずれる");
    assert_color(pixel(&pixels[1], 8, 8), [0, 0, 0], "2 枚目の左上は空");
}

#[test]
fn crop_splits_one_view_across_surfaces_2d() {
    let Some(mut scene) = scene(SHADER_2D) else { return };
    let second = scene.gpu.add_offscreen(SIZE, SIZE);
    let mut manager = manager_2d(&mut scene);
    let mut object = red_and_green(&scene);
    let full = Vector2f::new(128.0, 64.0);
    let size = Vector2f::new(64.0, 64.0);
    let views = [
        (scene.surface, manager.view().crop(full, Vector2f::ZERO, size).into()),
        (second, manager.view().crop(full, Vector2f::new(64.0, 0.0), size).into()),
    ];

    let (pixels, _, _) = draw_views(&mut scene, &mut manager, &mut object, &views);

    assert_color(pixel(&pixels[0], 8, 8), [255, 0, 0], "左半分");
    assert_color(pixel(&pixels[1], 8, 8), [0, 255, 0], "右半分");
    assert_color(pixel(&pixels[0], 40, 8), [0, 0, 0], "左半分の右側は空");
    // 切り取った後の行列で視界を判定するため、範囲の外の正方形は省かれる
    for (surface, _) in &views {
        let resources = &manager.core.resources[&crate::gpu::DrawTarget::Surface(*surface)].0;
        let count: u32 = resources.last_batches.iter().map(|&(_, n)| n).sum();
        assert_eq!(count, 1, "引数は Object ごとに 1 つ");
    }
}

#[test]
fn crop_cuts_off_center_frustum_3d() {
    let Some(mut scene) = scene(SHADER_3D) else { return };
    let second = scene.gpu.add_offscreen(SIZE, SIZE);
    let mut manager = manager_3d(&mut scene);
    // 全体（128×64、縦横比 2）の右半分に入る位置の正方形
    let mut quad = Object3D::new(&scene.gpu);
    quad.memory_update_type(MemoryUpdateType::Static).paint_type(PaintType::Fill).shader(scene.shader).cull_mode(CullMode::None);
    quad.add_instance(Instance3D {
        transform: Matrix4f::from_translation(Vector3f::new(1.5, 0.0, 0.0)) * Matrix4f::from_scale(Vector3f::new(0.5, 0.5, 1.0)),
        color: Color::rgb(1.0, 0.0, 0.0),
        ..Instance3D::default()
    });
    let full = Vector2f::new(128.0, 64.0);
    let size = Vector2f::new(64.0, 64.0);
    let left: DrawView = manager.view().crop(full, Vector2f::ZERO, size).into();
    let right: DrawView = manager.view().crop(full, Vector2f::new(64.0, 0.0), size).into();

    scene.gpu.begin_frame();
    quad.begin();
    for (x, y) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
        quad.vertex(Vertex::new_position_color(x, y, 0.0, 1.0, 1.0, 1.0, 1.0));
    }
    quad.end(&mut manager);
    scene.gpu.end_frame(&mut scene.resources, &[
        SurfaceDraw { surface: scene.surface, clear_color: Some(Color::BLACK), views: std::slice::from_ref(&left), masks: &[] },
        SurfaceDraw { surface: second, clear_color: Some(Color::BLACK), views: std::slice::from_ref(&right), masks: &[] },
    ], &mut [&mut manager])
    .unwrap();

    // 全体の行列での x の位置を、右半分のピクセルに直して確かめる
    let id = manager.default_camera_id();
    let whole = manager.view_projection(id, full) * crate::math::Vector4f::new(1.5, 0.0, 0.0, 1.0);
    let full_x = (whole.x / whole.w + 1.0) * 0.5 * full.x;
    let right_x = (full_x - 64.0) as u32;
    let left_pixels = scene.gpu.read_pixels(scene.surface);
    let right_pixels = scene.gpu.read_pixels(second);

    assert!(right_x < SIZE, "正方形は右半分にある: {full_x}");
    assert_color(pixel(&right_pixels, right_x, SIZE / 2), [255, 0, 0], "右半分に映る");
    assert_color(pixel(&right_pixels, SIZE - 2, SIZE / 2), [0, 0, 0], "右半分の右端は空");
    assert!(left_pixels.iter().all(|p| p[..3] == [0, 0, 0]), "左半分には映らない");

    // view_projection_in は切り取りを含む
    let cropped = manager.view_projection_in(&right, id, size) * crate::math::Vector4f::new(1.5, 0.0, 0.0, 1.0);
    let cropped_x = (cropped.x / cropped.w + 1.0) * 0.5 * size.x;
    assert!((cropped_x - (full_x - 64.0)).abs() < 1e-3, "{cropped_x} と {full_x}");
}

#[test]
fn surface_resources_are_dropped_after_unused_frames() {
    let Some(mut scene) = scene(SHADER_2D) else { return };
    let second = scene.gpu.add_offscreen(SIZE, SIZE);
    let mut manager = manager_2d(&mut scene);
    let mut object = red_and_green(&scene);
    let both = [(scene.surface, DrawView::new(&manager)), (second, DrawView::new(&manager))];
    let only_first = [(scene.surface, DrawView::new(&manager))];

    draw_views(&mut scene, &mut manager, &mut object, &both);
    assert_eq!(manager.core.resources.len(), 2);

    for _ in 0..=scene.gpu.config().gc_unused_frames {
        draw_views(&mut scene, &mut manager, &mut object, &only_first);
    }
    assert_eq!(manager.core.resources.len(), 1, "描かなくなったサーフェスのバッファは捨てる");
}

#[test]
fn view_projection_in_uses_replaced_camera() {
    let Some(mut scene) = scene(SHADER_2D) else { return };
    let mut manager = manager_2d(&mut scene);
    let id = manager.default_camera_id();
    let other = manager.add_camera(camera_at(10.0));
    let view: DrawView = manager.view().camera(id, camera_at(64.0)).into();
    let viewport = Vector2f::new(64.0, 64.0);

    assert_eq!(manager.view_projection_in(&DrawView::new(&manager), id, viewport), manager.view_projection(id, viewport));
    let replaced = manager.add_camera(camera_at(64.0));
    assert_eq!(manager.view_projection_in(&view, id, viewport), manager.view_projection(replaced, viewport));
    // 差し替えていないカメラは DrawManager のまま
    assert_eq!(manager.view_projection_in(&view, other, viewport), manager.view_projection(other, viewport));
}

fn misuse_message(f: impl FnOnce(&mut Scene, &mut DrawManager2D, &mut DrawManager2D)) -> String {
    let Some(mut scene) = scene(SHADER_2D) else { return "GPU なし".into() };
    let mut first = manager_2d(&mut scene);
    let mut second = manager_2d(&mut scene);
    let error = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&mut scene, &mut first, &mut second))).unwrap_err();

    error.downcast_ref::<String>().cloned().or_else(|| error.downcast_ref::<&str>().map(|s| s.to_string())).unwrap()
}

#[test]
fn draw_view_misuse_panics() {
    if scene(SHADER_2D).is_none() {
        return;
    }

    // draw_managers に同じ DrawManager* を 2 回渡すのは、&mut が 2 つになるためコンパイルエラー（テストは書けない）

    let message = misuse_message(|scene, first, second| {
        scene.gpu.begin_frame();
        let view = DrawView::new(second);
        let _ = scene.gpu.end_frame(&mut scene.resources, &[SurfaceDraw { surface: scene.surface, clear_color: None, views: &[view], masks: &[] }], &mut [first]);
    });
    assert!(message.contains("draw_managers に渡されていません"), "{message}");

    let message = misuse_message(|scene, first, _| {
        scene.gpu.begin_frame();
        let views = [DrawView::new(first), DrawView::new(first)];
        let _ = scene.gpu.end_frame(&mut scene.resources, &[SurfaceDraw { surface: scene.surface, clear_color: None, views: &views, masks: &[] }], &mut [first]);
    });
    assert!(message.contains("同じ DrawManager の DrawView が 2 つ以上"), "{message}");

    let message = misuse_message(|scene, first, _| {
        let removed = first.add_camera(camera_at(0.0));
        let view: DrawView = first.view().camera(removed, camera_at(1.0)).into();
        first.remove_camera(removed);
        scene.gpu.begin_frame();
        let _ = scene.gpu.end_frame(&mut scene.resources, &[SurfaceDraw { surface: scene.surface, clear_color: None, views: &[view], masks: &[] }], &mut [first]);
    });
    assert!(message.contains("削除済みの CameraId"), "{message}");

    let message = misuse_message(|_, first, second| {
        let _ = first.view().camera(second.default_camera_id(), camera_at(0.0));
    });
    assert!(message.contains("別の DrawManager の CameraId"), "{message}");

    let message = misuse_message(|_, first, _| {
        let id = first.default_camera_id();
        let _ = first.view().camera(id, camera_at(0.0)).camera(id, camera_at(1.0));
    });
    assert!(message.contains("2 回差し替えられました"), "{message}");
}

// ---- 切り取り（§10 切り取り）----

// lonas::wgsl::clip を使い、アルファに切り取りの濃さを掛けるシェーダー
const SHADER_CLIP: &str = "
@group(0) @binding(0) var<uniform> camera: Camera;
@group(0) @binding(1) var<storage, read> instances: array<Instance2D>;
@group(0) @binding(2) var<storage, read> instance_order: array<u32>;

struct VertexOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) color: vec4<f32>,
    @location(1) @interpolate(flat) clip_index: u32,
}

@vertex
fn vs(@location(0) position: vec3<f32>, @location(1) color: vec4<f32>, @builtin(instance_index) index: u32) -> VertexOut {
    let inst = instances[instance_order[index]];
    let world = position.xy * inst.scale + inst.position;
    return VertexOut(camera.view_projection * vec4(world, 0.0, 1.0), color * inst.color, lonas_clip_index(index));
}

@fragment
fn fs(in: VertexOut) -> @location(0) vec4<f32> {
    return vec4(in.color.rgb, in.color.a * lonas_clip_coverage(in.clip, in.clip_index));
}
";

fn clip_scene() -> Option<Scene> {
    let clip = crate::wgsl::clip(&test_config().bindings);
    let mut scene = scene(SHADER_2D)?;
    scene.shader = scene.resources.register_shader(&format!("{STRUCTS}{clip}{SHADER_CLIP}")).unwrap();
    Some(scene)
}

fn clipped_object(scene: &Scene, color: Color) -> Object2D {
    let mut object = square_object_2d(scene, color, Vector2f::ZERO);
    object.blend(Blend::Alpha);
    object
}

#[test]
fn clip_rect_cuts_and_batches_only_the_same_rect() {
    let Some(mut scene) = scene(SHADER_2D) else { return };
    let mut manager = manager_2d(&mut scene);
    let mut left = square_object_2d(&scene, Color::WHITE, Vector2f::ZERO);
    let mut right = square_object_2d(&scene, Color::WHITE, Vector2f::ZERO);
    let mut also_left = square_object_2d(&scene, Color::WHITE, Vector2f::ZERO);
    left.clip_rect(Some(Rect::new(0.0, 0.0, 16.0, 64.0)));
    right.clip_rect(Some(Rect::new(48.0, 0.0, 16.0, 64.0)));

    let pixels = draw_2d(&mut scene, &mut manager, &mut [&mut left, &mut right], 64.0);
    assert_color(pixel(&pixels, 8, 8), [255, 255, 255], "左の四角の中");
    assert_color(pixel(&pixels, 32, 8), [0, 0, 0], "どちらの四角の外");
    assert_color(pixel(&pixels, 56, 8), [255, 255, 255], "右の四角の中");
    // 四角が違うのでまとめない
    assert_eq!(manager.core.single_resources().last_batches, vec![(0, 1), (1, 1)]);

    // 同じ四角どうしはまとめる。続いていない同じ四角はまとめない（描く順を守る）
    also_left.clip_rect(Some(Rect::new(0.0, 0.0, 16.0, 64.0)));
    draw_2d(&mut scene, &mut manager, &mut [&mut left, &mut also_left, &mut right], 64.0);
    assert_eq!(manager.core.single_resources().last_batches, vec![(0, 2), (2, 1)]);

    // 画面の外の四角は描かない。外せば全体を描く
    left.clip_rect(Some(Rect::new(100.0, 100.0, 10.0, 10.0)));
    right.clip_rect(None);
    let pixels = draw_2d(&mut scene, &mut manager, &mut [&mut left], 32.0);
    assert_color(pixel(&pixels, 8, 8), [0, 0, 0], "画面の外の四角");
    // 四角の外に丸ごと出ているインスタンスは Compute で省く
    assert_eq!(instance_counts(&scene, &mut manager), vec![0]);
    let pixels = draw_2d(&mut scene, &mut manager, &mut [&mut right], 64.0);
    assert_color(pixel(&pixels, 32, 32), [255, 255, 255], "切り取りなし");
}

#[test]
fn clip_rounded_cuts_corners_smoothly() {
    let Some(mut scene) = clip_scene() else { return };
    let mut manager = manager_2d(&mut scene);
    let mut object = clipped_object(&scene, Color::WHITE);
    object.clip_rounded(&[RoundedRect::uniform(Rect::new(8.0, 8.0, 48.0, 48.0), 16.0)]);

    let pixels = draw_2d(&mut scene, &mut manager, &mut [&mut object], 64.0);
    assert_color(pixel(&pixels, 32, 32), [255, 255, 255], "中");
    assert_color(pixel(&pixels, 4, 32), [0, 0, 0], "四角の外");
    assert_color(pixel(&pixels, 10, 10), [0, 0, 0], "丸めた角の外");
    assert_color(pixel(&pixels, 32, 9), [255, 255, 255], "辺の内側");
    // 角の円の縁（中心 (24, 24)・半径 16）は 1 画素の幅で、なかばの濃さ
    let edge = 24.0 - 16.0 / std::f32::consts::SQRT_2;
    let partial = pixel(&pixels, edge as u32, edge as u32)[0];
    assert!(partial > 20 && partial < 235, "縁の濃さ {partial}");

    // 2 つの角の丸い四角は、重なった所だけを描く
    object.clip_rounded(&[RoundedRect::uniform(Rect::new(0.0, 0.0, 40.0, 64.0), 0.0), RoundedRect::uniform(Rect::new(24.0, 0.0, 40.0, 64.0), 0.0)]);
    let pixels = draw_2d(&mut scene, &mut manager, &mut [&mut object], 64.0);
    assert_color(pixel(&pixels, 32, 32), [255, 255, 255], "重なり");
    assert_color(pixel(&pixels, 10, 32), [0, 0, 0], "左だけ");
    assert_color(pixel(&pixels, 50, 32), [0, 0, 0], "右だけ");

    // 5 つ目からは捨てる
    object.clip_rounded(&[RoundedRect::default(); 5]);
    assert_eq!(object.get_clip_rounded().len(), 4);
}

#[test]
fn clip_follows_the_camera() {
    let Some(mut scene) = clip_scene() else { return };
    // 2 倍に拡大し、(16, 16) を左上にするカメラ
    let mut manager =
        DrawManager2D::new(&mut scene.gpu, Camera2D { position: Vector2f::new(16.0, 16.0), rotation: 0.0, zoom: 2.0 }, VertexLayout::PositionColor);
    let mut object = clipped_object(&scene, Color::WHITE);
    // カメラの座標で (16, 16)〜(32, 32)。画面では (0, 0)〜(32, 32)
    object.clip_rounded(&[RoundedRect::uniform(Rect::new(16.0, 16.0, 16.0, 16.0), 0.0)]);
    object.clip_rect(Some(Rect::new(16.0, 16.0, 16.0, 16.0)));

    let pixels = draw_2d(&mut scene, &mut manager, &mut [&mut object], 64.0);
    assert_color(pixel(&pixels, 16, 16), [255, 255, 255], "中");
    assert_color(pixel(&pixels, 40, 16), [0, 0, 0], "四角の外");
    assert_color(pixel(&pixels, 16, 40), [0, 0, 0], "四角の外（下）");
}

#[test]
fn mask_multiplies_density_and_inverts() {
    let Some(mut scene) = clip_scene() else { return };
    let mut manager = manager_2d(&mut scene);
    let mut mask_manager = manager_2d(&mut scene);
    let mask = scene.gpu.create_mask_target(scene.surface);
    let mut shape = square_object_2d(&scene, Color::WHITE, Vector2f::ZERO);
    let mut object = clipped_object(&scene, Color::WHITE);
    object.mask(Some((mask, false)));

    let mut frame = |scene: &mut Scene, object: &mut Object2D, mask_manager: &mut DrawManager2D, manager: &mut DrawManager2D| {
        scene.gpu.begin_frame();
        shape.begin();
        square_2d(&mut shape, 16.0);
        shape.end(mask_manager);
        object.begin();
        square_2d(object, 64.0);
        object.end(manager);
        scene
            .gpu
            .end_frame(
                &mut scene.resources,
                &[SurfaceDraw {
                    surface: scene.surface,
                    clear_color: Some(Color::BLACK),
                    views: &[DrawView::new(&*manager)],
                    masks: &[MaskDraw { target: mask, views: &[DrawView::new(&*mask_manager)] }],
                }],
                &mut [manager, mask_manager],
            )
            .unwrap();
        scene.gpu.read_pixels(scene.surface)
    };

    let pixels = frame(&mut scene, &mut object, &mut mask_manager, &mut manager);
    assert_color(pixel(&pixels, 8, 8), [255, 255, 255], "マスクの形の中");
    assert_color(pixel(&pixels, 32, 32), [0, 0, 0], "マスクの形の外");

    object.mask(Some((mask, true)));
    let pixels = frame(&mut scene, &mut object, &mut mask_manager, &mut manager);
    assert_color(pixel(&pixels, 8, 8), [0, 0, 0], "invert：形の中");
    assert_color(pixel(&pixels, 32, 32), [255, 255, 255], "invert：形の外");

    // 消したマスクはマスクなしで描く
    scene.gpu.remove_mask_target(mask);
    assert!(!scene.gpu.is_mask_target_valid(mask));
    let pixels = draw_2d(&mut scene, &mut manager, &mut [&mut object], 64.0);
    assert_color(pixel(&pixels, 8, 8), [255, 255, 255], "消したマスク");
    assert_color(pixel(&pixels, 32, 32), [255, 255, 255], "消したマスク（外）");
}

// マスクの濃さは描く物のアルファ。色（赤）は使わない（マスクの画像は R8Unorm で、Lonas がアルファを赤へ移す）
#[test]
fn mask_uses_alpha_not_color() {
    let Some(mut scene) = clip_scene() else { return };
    let mut manager = manager_2d(&mut scene);
    let mut mask_manager = manager_2d(&mut scene);
    let mask = scene.gpu.create_mask_target(scene.surface);
    // 左は黒で不透明、右は黒で半分の濃さ
    let mut solid = square_object_2d(&scene, Color::new(0.0, 0.0, 0.0, 1.0), Vector2f::ZERO);
    let mut half = square_object_2d(&scene, Color::new(0.0, 0.0, 0.0, 0.5), Vector2f::new(32.0, 0.0));
    let mut object = clipped_object(&scene, Color::WHITE);
    object.mask(Some((mask, false)));

    scene.gpu.begin_frame();
    for shape in [&mut solid, &mut half] {
        shape.begin();
        square_2d(shape, 32.0);
        shape.end(&mut mask_manager);
    }
    object.begin();
    square_2d(&mut object, 64.0);
    object.end(&mut manager);
    scene
        .gpu
        .end_frame(
            &mut scene.resources,
            &[SurfaceDraw {
                surface: scene.surface,
                clear_color: Some(Color::BLACK),
                views: &[DrawView::new(&manager)],
                masks: &[MaskDraw { target: mask, views: &[DrawView::new(&mask_manager)] }],
            }],
            &mut [&mut manager, &mut mask_manager],
        )
        .unwrap();
    let pixels = scene.gpu.read_pixels(scene.surface);

    assert_color(pixel(&pixels, 16, 16), [255, 255, 255], "黒で不透明の形の中");
    let [r, ..] = pixel(&pixels, 48, 16);
    assert!((60..=220).contains(&r), "半分の濃さの形の中が中間の明るさでありません: {r}");
    assert_color(pixel(&pixels, 16, 48), [0, 0, 0], "形の外");

    // マスクの画像は 1 画素 1 バイト
    let textures = scene.gpu.surface_masks(scene.surface).textures().unwrap();
    assert_eq!(textures.texture().format(), wgpu::TextureFormat::R8Unorm);
}

#[test]
fn masks_follow_surface_size_and_msaa() {
    let mut config = test_config();
    config.initial_anti_aliasing = crate::config::AntiAliasing::Msaa { sample_count: 4 };
    let clip = crate::wgsl::clip(&config.bindings);
    let Ok(mut gpu) = GpuContext::new_headless(config) else { return };
    let surface = gpu.add_offscreen(SIZE, SIZE);
    let mut resources = ResourceManager::new(resource_config());
    let shader = resources.register_shader(&format!("{STRUCTS}{clip}{SHADER_CLIP}")).unwrap();
    let mut scene = Scene { gpu, surface, resources, shader };
    let mut manager = manager_2d(&mut scene);
    let mut mask_manager = manager_2d(&mut scene);
    let mask = scene.gpu.create_mask_target(scene.surface);
    // マスクを 2 つ作り、2 つ目にだけ描く
    let other = scene.gpu.create_mask_target(scene.surface);
    let mut shape = square_object_2d(&scene, Color::WHITE, Vector2f::new(32.0, 0.0));
    let mut object = clipped_object(&scene, Color::WHITE);
    object.mask(Some((other, false)));

    scene.gpu.begin_frame();
    shape.begin();
    square_2d(&mut shape, 32.0);
    shape.end(&mut mask_manager);
    object.begin();
    square_2d(&mut object, 64.0);
    object.end(&mut manager);
    scene
        .gpu
        .end_frame(
            &mut scene.resources,
            &[SurfaceDraw {
                surface: scene.surface,
                clear_color: Some(Color::BLACK),
                views: &[DrawView::new(&manager)],
                masks: &[MaskDraw { target: other, views: &[DrawView::new(&mask_manager)] }],
            }],
            &mut [&mut manager, &mut mask_manager],
        )
        .unwrap();
    let pixels = scene.gpu.read_pixels(scene.surface);

    assert_color(pixel(&pixels, 48, 8), [255, 255, 255], "2 つ目のマスクの形の中");
    assert_color(pixel(&pixels, 16, 8), [0, 0, 0], "2 つ目のマスクの形の外");
    let textures = scene.gpu.surface_masks(scene.surface).textures().unwrap();
    assert_eq!(textures.texture().size(), wgpu::Extent3d { width: SIZE, height: SIZE, depth_or_array_layers: 2 });
    let _ = mask;
}

type MaskCase = fn(&mut Scene, MaskTargetId, SurfaceId);

#[test]
fn mask_misuse_panics() {
    let cases: [(&str, MaskCase); 2] = [
        ("別のサーフェスのマスク", |scene, mask, other| {
            scene.gpu.begin_frame();
            let _ = scene.gpu.end_frame(
                &mut scene.resources,
                &[SurfaceDraw { surface: other, clear_color: None, views: &[], masks: &[MaskDraw { target: mask, views: &[] }] }],
                &mut [],
            );
        }),
        ("削除済みの MaskTargetId", |scene, mask, _| {
            scene.gpu.remove_mask_target(mask);
            scene.gpu.begin_frame();
            let _ = scene.gpu.end_frame(
                &mut scene.resources,
                &[SurfaceDraw { surface: scene.surface, clear_color: None, views: &[], masks: &[MaskDraw { target: mask, views: &[] }] }],
                &mut [],
            );
        }),
    ];

    for (expected, case) in cases {
        let Some(mut scene) = scene(SHADER_2D) else { return };
        let mask = scene.gpu.create_mask_target(scene.surface);
        let other = scene.gpu.add_offscreen(SIZE, SIZE);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| case(&mut scene, mask, other)));
        let message = result.expect_err(expected);
        let message = message.downcast_ref::<String>().cloned().or_else(|| message.downcast_ref::<&str>().map(|s| s.to_string())).unwrap();
        assert!(message.contains(expected), "{message}");
    }
}

#[test]
fn released_object_moves_to_another_manager() {
    let Some(mut scene) = scene(SHADER_2D) else { return };
    let mut first = manager_2d(&mut scene);
    // 右に 32 ずらすカメラの DrawManager2D
    let mut second =
        DrawManager2D::new(&mut scene.gpu, Camera2D { position: Vector2f::new(-32.0, 0.0), rotation: 0.0, zoom: 1.0 }, VertexLayout::PositionColor);
    let mut object = square_object_2d(&scene, Color::WHITE, Vector2f::ZERO);

    let pixels = draw_2d(&mut scene, &mut first, &mut [&mut object], 16.0);
    assert_color(pixel(&pixels, 8, 8), [255, 255, 255], "初めの DrawManager");

    // 放した後は別の DrawManager に end できる。keep でも全部を送り直す
    object.release();
    scene.gpu.begin_frame();
    object.keep(&mut second);
    scene
        .gpu
        .end_frame(
            &mut scene.resources,
            &[SurfaceDraw { surface: scene.surface, clear_color: Some(Color::BLACK), views: &[DrawView::new(&first), DrawView::new(&second)], masks: &[] }],
            &mut [&mut first, &mut second],
        )
        .unwrap();
    let pixels = scene.gpu.read_pixels(scene.surface);
    assert_color(pixel(&pixels, 8, 8), [0, 0, 0], "初めの DrawManager では描かない");
    assert_color(pixel(&pixels, 40, 8), [255, 255, 255], "次の DrawManager");

    // 次のフレームも次の DrawManager で描け、初めの DrawManager に渡すと panic
    let pixels = draw_2d(&mut scene, &mut second, &mut [&mut object], 16.0);
    assert_color(pixel(&pixels, 40, 8), [255, 255, 255], "次のフレーム");
    scene.gpu.begin_frame();
    object.begin();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        object.end(&mut first);
    }));
    assert!(result.is_err(), "初めの DrawManager に戻すには release が要る");
}

#[test]
fn text_shader_uses_clip() {
    #[cfg(feature = "text")]
    {
        use crate::text::GlyphMethod;
        use crate::wgsl::Dimension as ShaderDimension;

        let mut resources = ResourceManager::new(resource_config());
        let bindings = test_config().bindings;
        let text = resources.register_shader(&crate::wgsl::text_shader(&bindings, GlyphMethod::Vector, ShaderDimension::D2)).unwrap();
        let plain = resources.register_shader(&format!("{STRUCTS}{SHADER_2D}")).unwrap();
        let clip = resources.register_shader(&format!("{STRUCTS}{}{SHADER_CLIP}", crate::wgsl::clip(&bindings))).unwrap();

        assert!(resources.shader_uses_clip(text));
        assert!(resources.shader_uses_clip(clip));
        assert!(!resources.shader_uses_clip(plain));
    }
}

// ---- BGRA・外の GPU の絵（§11 画像の形式・外の GPU の絵）----

// アトラスの 0 段目の、x, y から w × h の画素（RGBA）を読み戻す
fn read_atlas(scene: &Scene, layer: u32, x: u32, y: u32, width: u32, height: u32) -> Vec<[u8; 4]> {
    let atlas = scene.gpu.renderer().atlas().texture();
    let device = scene.gpu.device();
    let row = (width * 4).next_multiple_of(256);
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: (row * height) as u64,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&Default::default());

    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo { texture: atlas, mip_level: 0, origin: wgpu::Origin3d { x, y, z: layer }, aspect: wgpu::TextureAspect::All },
        wgpu::TexelCopyBufferInfo { buffer: &readback, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: None } },
        wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
    );
    scene.gpu.queue().submit([encoder.finish()]);
    readback.map_async(wgpu::MapMode::Read, .., |result| result.unwrap());
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();

    let data = readback.get_mapped_range(..).unwrap();
    (0..height)
        .flat_map(|j| (0..width).map(move |i| (j, i)))
        .map(|(j, i)| {
            let index = (j * row + i * 4) as usize;
            [data[index], data[index + 1], data[index + 2], data[index + 3]]
        })
        .collect()
}

// RGBA の並びを BGRA に
fn to_bgra(rgba: &[u8]) -> Vec<u8> {
    rgba.chunks(4).flat_map(|p| [p[2], p[1], p[0], p[3]]).collect()
}

#[test]
fn bgra_texture_is_drawn_like_rgba() {
    let Some(mut scene) = scene(SHADER_TEXTURED) else { return };
    let mut manager = manager_uv(&mut scene);
    let texture = scene.resources.register_texture_bgra(2, 2, &to_bgra(&QUADRANTS)).unwrap();
    let mut sprite = textured_square(&scene, Vector2f::ZERO);
    sprite.texture(texture);

    let pixels = draw_textured(&mut scene, &mut manager, &mut [&mut sprite]);
    assert_color(pixel(&pixels, 8, 8), [255, 0, 0], "左上");
    assert_color(pixel(&pixels, 24, 8), [0, 255, 0], "右上");
    assert_color(pixel(&pixels, 8, 24), [0, 0, 255], "左下");
    assert_color(pixel(&pixels, 24, 24), [255, 255, 255], "右下");

    // BGRA で替える。転送先のテクスチャは使い回す
    let reversed: Vec<u8> = QUADRANTS.chunks(4).rev().flatten().copied().collect();
    let source = scene.gpu.renderer().atlas().source(texture.slot()).unwrap().clone();
    scene.resources.update_texture_bgra(texture, &to_bgra(&reversed)).unwrap();
    let pixels = draw_textured(&mut scene, &mut manager, &mut [&mut sprite]);
    assert_eq!(scene.gpu.renderer().atlas().source(texture.slot()), Some(&source));
    assert_color(pixel(&pixels, 8, 8), [255, 255, 255], "替えた後の左上");
    assert_color(pixel(&pixels, 24, 24), [255, 0, 0], "替えた後の右下");

    // RGBA で替えたら、転送先のテクスチャは手放す
    scene.resources.update_texture_rgba(texture, &QUADRANTS).unwrap();
    let pixels = draw_textured(&mut scene, &mut manager, &mut [&mut sprite]);
    assert!(scene.gpu.renderer().atlas().source(texture.slot()).is_none());
    assert_color(pixel(&pixels, 8, 8), [255, 0, 0], "RGBA に戻した左上");
}

// GPU で写しても、値は 1 も変わらない（sRGB を線形に直して sRGB に戻す）。余白は端の画素の複製
#[test]
fn bgra_copy_is_exact_and_padded_with_edges() {
    let Some(mut scene) = scene(SHADER_TEXTURED) else { return };
    let mut manager = manager_uv(&mut scene);
    let rgba: Vec<u8> = (0..256u32).flat_map(|i| [i as u8, 255 - i as u8, (i * 7 % 256) as u8, (i * 3 % 256) as u8]).collect();
    let texture = scene.resources.register_texture_bgra(256, 1, &to_bgra(&rgba)).unwrap();
    draw_textured(&mut scene, &mut manager, &mut []);

    let p = scene.gpu.renderer().atlas().placement(texture.slot()).unwrap();
    let inner = read_atlas(&scene, p.layer, p.inner_x, p.inner_y, 256, 1);
    let expected: Vec<[u8; 4]> = rgba.chunks(4).map(|c| [c[0], c[1], c[2], c[3]]).collect();
    assert_eq!(inner, expected);

    // 左上の余白の角は、左上の画素
    let corner = read_atlas(&scene, p.layer, p.outer_x, p.outer_y, 1, 1);
    assert_eq!(corner[0], expected[0]);
}

#[test]
fn external_frame_size_mismatch_is_err() {
    // 外の絵を作れる環境でだけ確かめる
    #[cfg(target_vendor = "apple")]
    {
        let Some(mut scene) = scene(SHADER_TEXTURED) else { return };
        let surface = io_surface::create(2, 2, &to_bgra(&QUADRANTS));
        let texture = scene.resources.register_texture_rgba(1, 1, &[0; 4]).unwrap();
        let frame = scene.gpu.import_external_image(io_surface::image(&surface)).unwrap();

        let error = scene.resources.update_external_texture(texture, frame).unwrap_err();
        assert!(matches!(
            error,
            crate::error::LonasError::ExternalTextureSizeMismatch { width: 1, height: 1, frame_width: 2, frame_height: 2 }
        ));
    }
}

// テスト用の IOSurface。中身はテストの準備として CPU で書く（Lonas の道は CPU を通らない）
#[cfg(target_vendor = "apple")]
pub(super) mod io_surface {
    use std::ptr::NonNull;

    use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString};
    use objc2_io_surface::{
        IOSurfaceLockOptions, IOSurfaceRef, kIOSurfaceBytesPerElement, kIOSurfaceHeight, kIOSurfacePixelFormat, kIOSurfaceWidth,
    };

    use crate::gpu::ExternalImage;

    pub(crate) fn create_with_format(width: u32, height: u32, format: &[u8; 4]) -> CFRetained<IOSurfaceRef> {
        // SAFETY: 定数の CFString を読むだけ
        let keys: [&CFString; 4] = unsafe { [kIOSurfaceWidth, kIOSurfaceHeight, kIOSurfaceBytesPerElement, kIOSurfacePixelFormat] };
        let values = [
            CFNumber::new_i32(width as i32),
            CFNumber::new_i32(height as i32),
            CFNumber::new_i32(4),
            CFNumber::new_i32(u32::from_be_bytes(*format) as i32),
        ];
        let values: Vec<&CFNumber> = values.iter().map(|value| &**value).collect();
        let properties = CFDictionary::from_slices(&keys, &values);

        // SAFETY: 正しい型の値だけを持つ辞書
        unsafe { IOSurfaceRef::new(properties.as_opaque()) }.expect("IOSurface を作れません")
    }

    // B, G, R, A の並びの bgra で埋めた IOSurface
    pub(crate) fn create(width: u32, height: u32, bgra: &[u8]) -> CFRetained<IOSurfaceRef> {
        let surface = create_with_format(width, height, b"BGRA");
        fill(&surface, |x, y| {
            let i = ((y * width + x) * 4) as usize;
            [bgra[i], bgra[i + 1], bgra[i + 2], bgra[i + 3]]
        });
        surface
    }

    // 画素ごとに BGRA を返す関数で埋める
    pub(crate) fn fill(surface: &IOSurfaceRef, color: impl Fn(u32, u32) -> [u8; 4]) {
        // SAFETY: lock の間だけ、行の長さ（bytes_per_row）を守って書く
        unsafe {
            surface.lock(IOSurfaceLockOptions::empty(), std::ptr::null_mut());
            let base = surface.base_address().as_ptr().cast::<u8>();
            let row = surface.bytes_per_row();

            for y in 0..surface.height() {
                let line = std::slice::from_raw_parts_mut(base.add(y * row), surface.width() * 4);
                for (x, texel) in line.chunks_mut(4).enumerate() {
                    texel.copy_from_slice(&color(x as u32, y as u32));
                }
            }

            surface.unlock(IOSurfaceLockOptions::empty(), std::ptr::null_mut());
        }
    }

    pub(crate) fn image(surface: &IOSurfaceRef) -> ExternalImage {
        ExternalImage::IoSurface(NonNull::from(surface).cast())
    }
}

#[cfg(target_vendor = "apple")]
#[test]
fn io_surface_is_drawn_and_replaced() {
    let Some(mut scene) = scene(SHADER_TEXTURED) else { return };
    let mut manager = manager_uv(&mut scene);
    let first = io_surface::create(2, 2, &to_bgra(&QUADRANTS));
    let frame = scene.gpu.import_external_image(io_surface::image(&first)).unwrap();
    assert_eq!(frame.size(), (2, 2));
    let texture = scene.resources.register_external_texture(frame).unwrap();
    let mut sprite = textured_square(&scene, Vector2f::ZERO);
    sprite.texture(texture);

    let pixels = draw_textured(&mut scene, &mut manager, &mut [&mut sprite]);
    assert_color(pixel(&pixels, 8, 8), [255, 0, 0], "左上");
    assert_color(pixel(&pixels, 24, 8), [0, 255, 0], "右上");
    assert_color(pixel(&pixels, 8, 24), [0, 0, 255], "左下");
    assert_color(pixel(&pixels, 24, 24), [255, 255, 255], "右下");
    // 外の絵は、次に替えるまで持つ
    assert!(scene.gpu.renderer().atlas().source(texture.slot()).is_some());

    // 別の IOSurface に替える（動画の次のフレーム）
    let reversed: Vec<u8> = QUADRANTS.chunks(4).rev().flatten().copied().collect();
    let second = io_surface::create(2, 2, &to_bgra(&reversed));
    let frame = scene.gpu.import_external_image(io_surface::image(&second)).unwrap();
    scene.resources.update_external_texture(texture, frame).unwrap();
    let pixels = draw_textured(&mut scene, &mut manager, &mut [&mut sprite]);
    assert_color(pixel(&pixels, 8, 8), [255, 255, 255], "替えた後の左上");
    assert_color(pixel(&pixels, 24, 24), [255, 0, 0], "替えた後の右下");

    // 解除したら手放す
    scene.resources.unregister_texture(texture);
    draw_textured(&mut scene, &mut manager, &mut []);
    assert!(scene.gpu.renderer().atlas().source(texture.slot()).is_none());
}

#[cfg(target_vendor = "apple")]
#[test]
fn io_surface_with_other_pixel_format_is_err() {
    let Some(scene) = scene(SHADER_TEXTURED) else { return };
    let surface = io_surface::create_with_format(2, 2, b"RGBA");
    let error = scene.gpu.import_external_image(io_surface::image(&surface)).unwrap_err();
    assert!(matches!(error, crate::error::LonasError::UnsupportedExternalImage { .. }), "{error}");
}

// 3840×2160 の BGRA の IOSurface を、CPU で写さずにアトラスへ置いて描く（Aevon の 04d の 15 の 4）
#[cfg(target_vendor = "apple")]
#[test]
fn io_surface_4k_is_copied_on_gpu() {
    const W: u32 = 3840;
    const H: u32 = 2160;
    let mut config = test_config();
    config.texture_atlas.size = 4096;
    config.texture_atlas.mip_level_count = 1;
    let Some(mut scene) = scene_with(SHADER_TEXTURED, config) else { return };
    let mut manager = manager_uv(&mut scene);
    // 位置で色が変わる絵（B = x の下位、G = y の下位、R = x と y の上位、A = 255）
    let color = |x: u32, y: u32| [(x % 256) as u8, (y % 256) as u8, ((x / 256) * 16 + y / 256) as u8, 255];
    let surface = io_surface::create_with_format(W, H, b"BGRA");
    io_surface::fill(&surface, color);

    let frame = scene.gpu.import_external_image(io_surface::image(&surface)).unwrap();
    assert_eq!(frame.size(), (W, H));
    let texture = scene.resources.register_external_texture(frame).unwrap();
    let mut sprite = textured_square(&scene, Vector2f::ZERO);
    sprite.texture(texture);
    let pixels = draw_textured(&mut scene, &mut manager, &mut [&mut sprite]);
    // 画面の左上（0〜32）に、絵全体を縮めて描いている（Nearest）。画面の画素 (0, 0) の中心は、絵の (60, 33) に当たる
    let [b, g, r, _] = color(W / 64, H / 64);
    assert_color(pixel(&pixels, 0, 0), [r, g, b], "画面の左上");

    let p = scene.gpu.renderer().atlas().placement(texture.slot()).unwrap();
    for (x, y) in [(0, 0), (W - 1, 0), (0, H - 1), (W - 1, H - 1), (1234, 987), (2047, 1500)] {
        let [b, g, r, a] = color(x, y);
        let texel = read_atlas(&scene, p.layer, p.inner_x + x, p.inner_y + y, 1, 1)[0];
        assert_eq!(texel, [r, g, b, a], "({x}, {y}) の画素");
    }

    // 行をまるごと比べる（途中の行）
    let y = 1080;
    let row = read_atlas(&scene, p.layer, p.inner_x, p.inner_y + y, W, 1);
    for (x, texel) in row.iter().enumerate() {
        let [b, g, r, a] = color(x as u32, y);
        assert_eq!(*texel, [r, g, b, a], "({x}, {y}) の画素");
    }
}

// ---- 描く解像度（§11 描く解像度）----

// 倍率を決める。反映は次の begin_frame（draw_* の中で呼ぶ）
fn set_scale(scene: &mut Scene, scale: f32) {
    scene.gpu.set_render_scale(scene.surface, scale);
}

// 赤の正方形（0〜32）が、倍率 0.5 で 32 × 32 の絵に描かれ、面（64 × 64）いっぱいに線形で引き伸ばされる
#[test]
fn render_scale_half_is_stretched_to_full_surface() {
    let Some(mut scene) = scene(SHADER_2D) else { return };
    let mut manager = manager_2d(&mut scene);
    let mut square = square_object_2d(&scene, Color::rgb(1.0, 0.0, 0.0), Vector2f::ZERO);

    // 倍率 1 では小さい絵を作らない
    let full = draw_2d(&mut scene, &mut manager, &mut [&mut square], 32.0);
    assert_eq!(scene.gpu.scaled_size(scene.surface), None);

    set_scale(&mut scene, 0.5);
    let pixels = draw_2d(&mut scene, &mut manager, &mut [&mut square], 32.0);
    assert_eq!(scene.gpu.scaled_size(scene.surface), Some((SIZE / 2, SIZE / 2)));
    // 座標とカメラは倍率 1 の時と同じ。読み戻すのは面の大きさの絵
    assert_eq!(pixels.len(), (SIZE * SIZE) as usize);
    assert_eq!(scene.gpu.surface_size(scene.surface), Vector2f::new(SIZE as f32, SIZE as f32));
    assert_color(pixel(&pixels, 8, 8), [255, 0, 0], "左上は赤");
    assert_color(pixel(&pixels, 28, 28), [255, 0, 0], "正方形の右下の内側");
    assert_color(pixel(&pixels, 48, 48), [0, 0, 0], "右下はクリアの色");
    assert_color(pixel(&pixels, 63, 63), [0, 0, 0], "右下の隅もクリアの色（面いっぱいに出ている）");
    // 線形の拡大：境目（x = 31・32）は赤と黒の間の色。倍率 1 では白か黒のどちらか
    for x in [31, 32] {
        let [r, ..] = pixel(&pixels, x, 8);
        assert!(r > 20 && r < 250, "x = {x} の境目が混ざっていません: {r}");
    }
    assert_color(pixel(&full, 31, 8), [255, 0, 0], "倍率 1 の境目の内側");
    assert_color(pixel(&full, 32, 8), [0, 0, 0], "倍率 1 の境目の外側");

    // 1 に戻すと小さい絵を捨て、今までと同じ絵になる
    set_scale(&mut scene, 1.0);
    let pixels = draw_2d(&mut scene, &mut manager, &mut [&mut square], 32.0);
    assert_eq!(scene.gpu.scaled_size(scene.surface), None);
    assert_eq!(pixels, full);
}

// 0.75：大きさは四捨五入（64 × 0.75 = 48）
#[test]
fn render_scale_three_quarters() {
    let Some(mut scene) = scene(SHADER_2D) else { return };
    let mut manager = manager_2d(&mut scene);
    let mut square = square_object_2d(&scene, Color::rgb(0.0, 1.0, 0.0), Vector2f::new(16.0, 16.0));

    set_scale(&mut scene, 0.75);
    let pixels = draw_2d(&mut scene, &mut manager, &mut [&mut square], 32.0);
    assert_eq!(scene.gpu.scaled_size(scene.surface), Some((48, 48)));
    assert_color(pixel(&pixels, 32, 32), [0, 255, 0], "正方形（16〜48）の中");
    assert_color(pixel(&pixels, 8, 8), [0, 0, 0], "正方形の外（左上）");
    assert_color(pixel(&pixels, 56, 56), [0, 0, 0], "正方形の外（右下）");
}

// どのアンチエイリアスでも、同じ所に描かれる（MSAA・FXAA・TAA の絵は小さい絵の大きさで作る）
#[test]
fn render_scale_works_with_each_anti_aliasing() {
    let Some(mut scene) = scene(SHADER_2D) else { return };
    let mut manager = manager_2d(&mut scene);
    let mut square = square_object_2d(&scene, Color::rgb(1.0, 0.0, 0.0), Vector2f::ZERO);

    set_scale(&mut scene, 0.5);

    for mode in [AntiAliasing::None, AntiAliasing::Msaa { sample_count: 4 }, AntiAliasing::Fxaa, AntiAliasing::Taa] {
        scene.gpu.set_anti_aliasing(scene.surface, mode).unwrap();

        let mut pixels = Vec::new();
        for _ in 0..4 {
            pixels = draw_2d(&mut scene, &mut manager, &mut [&mut square], 32.0);
        }

        assert_eq!(scene.gpu.scaled_size(scene.surface), Some((SIZE / 2, SIZE / 2)), "{mode:?}");
        assert_color(pixel(&pixels, 12, 12), [255, 0, 0], &format!("{mode:?}：正方形の中"));
        assert_color(pixel(&pixels, 48, 48), [0, 0, 0], &format!("{mode:?}：正方形の外"));
        assert_color(pixel(&pixels, 12, 52), [0, 0, 0], &format!("{mode:?}：正方形の下"));
    }
}

// 3D：深度の絵も小さい絵の大きさで作る
#[test]
fn render_scale_works_with_3d_depth() {
    let Some(mut scene) = scene(SHADER_3D) else { return };
    let mut manager = manager_3d(&mut scene);
    let mut near = quad_3d(&scene, Color::rgb(1.0, 0.0, 0.0), 0.0, Blend::Opaque);
    let mut far = quad_3d(&scene, Color::rgb(0.0, 0.0, 1.0), -1.0, Blend::Opaque);

    set_scale(&mut scene, 0.5);
    let pixels = draw_3d(&mut scene, &mut manager, &mut [&mut near, &mut far]);
    assert_color(pixel(&pixels, SIZE / 2, SIZE / 2), [255, 0, 0], "手前が見える");
    assert_color(pixel(&pixels, 1, 1), [0, 0, 0], "隅はクリアの色");
}

// 切り取り（四角・角の丸い四角）は、倍率 1 の時と同じ座標で効く
#[test]
fn render_scale_keeps_clip_coordinates() {
    let Some(mut scene) = clip_scene() else { return };
    let mut manager = manager_2d(&mut scene);
    let mut object = clipped_object(&scene, Color::WHITE);
    object.clip_rect(Some(Rect::new(0.0, 0.0, 32.0, 64.0)));
    object.clip_rounded(&[RoundedRect::uniform(Rect::new(8.0, 8.0, 48.0, 48.0), 16.0)]);

    set_scale(&mut scene, 0.5);
    let pixels = draw_2d(&mut scene, &mut manager, &mut [&mut object], 64.0);
    assert_color(pixel(&pixels, 24, 32), [255, 255, 255], "両方の内側");
    assert_color(pixel(&pixels, 48, 32), [0, 0, 0], "四角の外");
    assert_color(pixel(&pixels, 3, 32), [0, 0, 0], "角の丸い四角の外");
    assert_color(pixel(&pixels, 10, 10), [0, 0, 0], "丸めた角の外");
}

// マスクは小さい絵の大きさで作り、倍率 1 の時と同じ所を切り取る（MSAA と一緒に）
#[test]
fn render_scale_keeps_masks() {
    let Some(mut scene) = clip_scene() else { return };
    let mut manager = manager_2d(&mut scene);
    let mut mask_manager = manager_2d(&mut scene);
    let mask = scene.gpu.create_mask_target(scene.surface);
    let mut shape = square_object_2d(&scene, Color::WHITE, Vector2f::new(32.0, 0.0));
    let mut object = clipped_object(&scene, Color::WHITE);
    object.mask(Some((mask, false)));

    set_scale(&mut scene, 0.5);
    scene.gpu.set_anti_aliasing(scene.surface, AntiAliasing::Msaa { sample_count: 4 }).unwrap();
    scene.gpu.begin_frame();
    shape.begin();
    square_2d(&mut shape, 32.0);
    shape.end(&mut mask_manager);
    object.begin();
    square_2d(&mut object, 64.0);
    object.end(&mut manager);
    scene
        .gpu
        .end_frame(
            &mut scene.resources,
            &[SurfaceDraw {
                surface: scene.surface,
                clear_color: Some(Color::BLACK),
                views: &[DrawView::new(&manager)],
                masks: &[MaskDraw { target: mask, views: &[DrawView::new(&mask_manager)] }],
            }],
            &mut [&mut manager, &mut mask_manager],
        )
        .unwrap();
    let pixels = scene.gpu.read_pixels(scene.surface);

    assert_color(pixel(&pixels, 48, 8), [255, 255, 255], "マスクの形（32〜64, 0〜32）の中");
    assert_color(pixel(&pixels, 16, 8), [0, 0, 0], "マスクの形の外（左）");
    assert_color(pixel(&pixels, 48, 48), [0, 0, 0], "マスクの形の外（下）");
    let textures = scene.gpu.surface_masks(scene.surface).textures().unwrap();
    assert_eq!(textures.texture().size(), wgpu::Extent3d { width: SIZE / 2, height: SIZE / 2, depth_or_array_layers: 1 });
}

// 透明：アルファも引き伸ばしで写る（透明にクリアした所は透明のまま）
#[test]
fn render_scale_keeps_alpha() {
    let Some(mut scene) = scene(SHADER_2D) else { return };
    let mut manager = manager_2d(&mut scene);
    let mut square = square_object_2d(&scene, Color::new(1.0, 0.0, 0.0, 1.0), Vector2f::ZERO);

    set_scale(&mut scene, 0.5);
    scene.gpu.begin_frame();
    square.begin();
    square_2d(&mut square, 32.0);
    square.end(&mut manager);
    scene
        .gpu
        .end_frame(
            &mut scene.resources,
            &[SurfaceDraw { surface: scene.surface, clear_color: Some(Color::new(0.0, 0.0, 0.0, 0.0)), views: &[DrawView::new(&manager)], masks: &[] }],
            &mut [&mut manager],
        )
        .unwrap();
    let pixels = scene.gpu.read_pixels(scene.surface);

    assert_eq!(pixel(&pixels, 8, 8), [255, 0, 0, 255], "正方形は不透明");
    assert_eq!(pixel(&pixels, 48, 48), [0, 0, 0, 0], "透明にクリアした所は透明");
}

// クリアしないサーフェスは、前のフレームの小さい絵の中身を残す
#[test]
fn render_scale_without_clear_keeps_previous_frame() {
    let Some(mut scene) = scene(SHADER_2D) else { return };
    let mut manager = manager_2d(&mut scene);
    let mut square = square_object_2d(&scene, Color::rgb(1.0, 0.0, 0.0), Vector2f::ZERO);

    set_scale(&mut scene, 0.5);
    draw_2d(&mut scene, &mut manager, &mut [&mut square], 32.0);
    scene.gpu.begin_frame();
    scene.gpu.end_frame(&mut scene.resources, &[SurfaceDraw { surface: scene.surface, clear_color: None, views: &[], masks: &[] }], &mut []).unwrap();
    let pixels = scene.gpu.read_pixels(scene.surface);

    assert_color(pixel(&pixels, 8, 8), [255, 0, 0], "前のフレームの赤");
    assert_color(pixel(&pixels, 48, 48), [0, 0, 0], "前のフレームの黒");
}

// ---- 無駄を減らす：まとめ（resolve）の回数・テクスチャの反映の submit・描くための絵を手放す ----

// MSAA のサーフェスに DrawView を並べても、まとめるのは最後のパスだけ。どの DrawView の物も、渡した順に重なって出る
#[test]
fn msaa_surface_with_several_views_shows_all_of_them() {
    let Some(mut scene) = scene(SHADER_2D) else { return };
    let mut managers = [manager_2d(&mut scene), manager_2d(&mut scene), manager_2d(&mut scene)];
    let colors = [Color::rgb(1.0, 0.0, 0.0), Color::rgb(0.0, 1.0, 0.0), Color::rgb(0.0, 0.0, 1.0)];
    // 16 画素ずつ右にずらした 32 画素の正方形。後の DrawView が前の上に重なる
    let mut objects: Vec<Object2D> = colors.iter().enumerate().map(|(index, &color)| square_object_2d(&scene, color, Vector2f::new(index as f32 * 16.0, 0.0))).collect();
    let mut draw = |scene: &mut Scene| {
        scene.gpu.begin_frame();
        for (object, manager) in objects.iter_mut().zip(managers.iter_mut()) {
            object.begin();
            square_2d(object, 32.0);
            object.end(manager);
        }
        let views: Vec<DrawView> = managers.iter().map(DrawView::new).collect();
        let [a, b, c] = &mut managers;
        scene
            .gpu
            .end_frame(&mut scene.resources, &[SurfaceDraw { surface: scene.surface, clear_color: Some(Color::BLACK), views: &views, masks: &[] }], &mut [a, b, c])
            .unwrap();
        scene.gpu.read_pixels(scene.surface)
    };

    let plain = draw(&mut scene);
    scene.gpu.set_anti_aliasing(scene.surface, AntiAliasing::Msaa { sample_count: 4 }).unwrap();
    let smooth = draw(&mut scene);

    assert_color(pixel(&smooth, 8, 8), [255, 0, 0], "1 つ目の DrawView");
    assert_color(pixel(&smooth, 24, 8), [0, 255, 0], "2 つ目の DrawView（1 つ目の上）");
    assert_color(pixel(&smooth, 40, 8), [0, 0, 255], "3 つ目の DrawView（2 つ目の上）");
    assert_color(pixel(&smooth, 60, 60), [0, 0, 0], "消した色");
    // 画素の境目に沿った正方形のため、MSAA でもアンチエイリアスなしと同じ絵になる
    assert!(smooth == plain, "MSAA でまとめた絵が、アンチエイリアスなしと違います");
}

// MSAA のマスクに DrawView を並べても、どの DrawView の形もマスクに入る（まとめるのはレイヤーの最後のパスだけ）
#[test]
fn msaa_mask_with_several_views_keeps_all_shapes() {
    let mut config = test_config();
    config.initial_anti_aliasing = crate::config::AntiAliasing::Msaa { sample_count: 4 };
    let clip = crate::wgsl::clip(&config.bindings);
    let Ok(mut gpu) = GpuContext::new_headless(config) else { return };
    let surface = gpu.add_offscreen(SIZE, SIZE);
    let mut resources = ResourceManager::new(resource_config());
    let shader = resources.register_shader(&format!("{STRUCTS}{clip}{SHADER_CLIP}")).unwrap();
    let mut scene = Scene { gpu, surface, resources, shader };
    let mut manager = manager_2d(&mut scene);
    let mut mask_managers = [manager_2d(&mut scene), manager_2d(&mut scene)];
    let mask = scene.gpu.create_mask_target(scene.surface);
    let mut shapes = [square_object_2d(&scene, Color::WHITE, Vector2f::ZERO), square_object_2d(&scene, Color::WHITE, Vector2f::new(48.0, 0.0))];
    let mut object = clipped_object(&scene, Color::WHITE);
    object.mask(Some((mask, false)));

    scene.gpu.begin_frame();
    for (shape, mask_manager) in shapes.iter_mut().zip(mask_managers.iter_mut()) {
        shape.begin();
        square_2d(shape, 16.0);
        shape.end(mask_manager);
    }
    object.begin();
    square_2d(&mut object, 64.0);
    object.end(&mut manager);
    let mask_views = [DrawView::new(&mask_managers[0]), DrawView::new(&mask_managers[1])];
    let [first, second] = &mut mask_managers;
    scene
        .gpu
        .end_frame(
            &mut scene.resources,
            &[SurfaceDraw {
                surface: scene.surface,
                clear_color: Some(Color::BLACK),
                views: &[DrawView::new(&manager)],
                masks: &[MaskDraw { target: mask, views: &mask_views }],
            }],
            &mut [&mut manager, first, second],
        )
        .unwrap();
    let pixels = scene.gpu.read_pixels(scene.surface);

    assert_color(pixel(&pixels, 8, 8), [255, 255, 255], "1 つ目の DrawView の形の中");
    assert_color(pixel(&pixels, 56, 8), [255, 255, 255], "2 つ目の DrawView の形の中");
    assert_color(pixel(&pixels, 32, 8), [0, 0, 0], "形の外");
}

// 同じフレームに、中身の差し替え → レイヤーを増やす登録 → 前からあるレイヤーへの登録 が続いても、どの中身も残る
// （命令をフレームの encoder にまとめても、レイヤーを増やすコピーの前後の順が守られる。§11 ミップマップ）
#[test]
fn texture_changes_in_one_frame_survive_layer_growth() {
    let mut config = test_config();
    config.texture_atlas.size = 64;
    config.texture_atlas.padding = 0;
    config.texture_atlas.mip_level_count = 2;
    config.texture_atlas.initial_layers = 1;
    config.texture_atlas.max_layers = 4;
    let Some(mut scene) = scene_with(SHADER_TEXTURED, config) else { return };
    let mut manager = manager_uv(&mut scene);
    let reversed: Vec<u8> = QUADRANTS.chunks(4).rev().flatten().copied().collect();
    let first = scene.resources.register_texture_rgba(2, 2, &QUADRANTS).unwrap();
    let mut sprite = textured_square(&scene, Vector2f::ZERO);
    let mut late_sprite = textured_square(&scene, Vector2f::new(32.0, 32.0));
    sprite.texture(first);
    draw_textured(&mut scene, &mut manager, &mut [&mut sprite]);
    assert_eq!(scene.gpu.renderer().atlas().layer_count(), 1);

    // 古い絵へ書く → 48×48 の 2 枚目でレイヤーが増える（古い絵から新しい絵へコピー）→ 新しい絵の、前からあるレイヤーへ書く
    scene.resources.update_texture_rgba(first, &reversed).unwrap();
    let big = vec![255; 48 * 48 * 4];
    for _ in 0..2 {
        scene.resources.register_texture_rgba(48, 48, &big).unwrap();
    }
    let late = scene.resources.register_texture_rgba(2, 2, &QUADRANTS).unwrap();
    late_sprite.texture(late);
    let pixels = draw_textured(&mut scene, &mut manager, &mut [&mut sprite, &mut late_sprite]);

    assert!(scene.gpu.renderer().atlas().layer_count() >= 2);
    assert_eq!(scene.gpu.renderer().atlas().placement(late.slot()).unwrap().layer, 0, "後から登録した絵が、前からあるレイヤーに入っていません");
    // コピーの前に書いた中身（差し替え）が、新しい絵に写っている
    assert_color(pixel(&pixels, 8, 8), [255, 255, 255], "差し替えた絵の左上");
    assert_color(pixel(&pixels, 24, 24), [255, 0, 0], "差し替えた絵の右下");
    // コピーの後に書いた中身が、コピーで上書きされていない
    assert_color(pixel(&pixels, 40, 40), [255, 0, 0], "後から登録した絵の左上");
    assert_color(pixel(&pixels, 56, 56), [255, 255, 255], "後から登録した絵の右下");
}

// release_surface_targets：描くための絵を手放し、次に描く時に作り直す。毎フレーム消すサーフェスでは、描かれる物は変わらない
#[test]
fn released_surface_targets_are_recreated_on_the_next_draw() {
    let Some((mut scene, mut manager, mut object)) = edge_scene() else { return };
    let mask = scene.gpu.create_mask_target(scene.surface);
    let draw = |scene: &mut Scene, manager: &mut DrawManager2D, object: &mut Object2D| {
        partial_pixels(scene, manager, object);
        scene.gpu.read_pixels(scene.surface)
    };

    // 持っていない時に呼んでも何もしない
    scene.gpu.release_surface_targets(scene.surface);
    assert!(!scene.gpu.has_surface_targets(scene.surface));

    for (mode, scale) in [(AntiAliasing::None, 1.0), (AntiAliasing::Msaa { sample_count: 4 }, 1.0), (AntiAliasing::Fxaa, 1.0), (AntiAliasing::Msaa { sample_count: 4 }, 0.5)] {
        scene.gpu.set_anti_aliasing(scene.surface, mode).unwrap();
        scene.gpu.set_render_scale(scene.surface, scale);
        let before = draw(&mut scene, &mut manager, &mut object);
        assert!(scene.gpu.has_surface_targets(scene.surface));

        // フレームの外で手放す
        scene.gpu.release_surface_targets(scene.surface);
        scene.gpu.release_surface_targets(scene.surface);
        assert!(!scene.gpu.has_surface_targets(scene.surface), "{mode:?}");
        assert!(draw(&mut scene, &mut manager, &mut object) == before, "{mode:?}：手放した後に描いた絵が違います");
        assert!(scene.gpu.has_surface_targets(scene.surface));

        // begin_frame の後で手放しても、その end_frame が作り直す
        scene.gpu.begin_frame();
        scene.gpu.release_surface_targets(scene.surface);
        scene.gpu.end_frame(&mut scene.resources, &[SurfaceDraw { surface: scene.surface, clear_color: Some(Color::BLACK), views: &[], masks: &[] }], &mut []).unwrap();
        assert!(scene.gpu.has_surface_targets(scene.surface));
        assert!(draw(&mut scene, &mut manager, &mut object) == before, "{mode:?}：フレームの中で手放した後に描いた絵が違います");
    }

    // 設定は変わらない。マスクも使える
    assert_eq!(scene.gpu.render_scale(scene.surface), 0.5);
    assert!(scene.gpu.is_mask_target_valid(mask));

    // TAA は履歴なしから始まるだけで、止まらない
    scene.gpu.set_anti_aliasing(scene.surface, AntiAliasing::Taa).unwrap();
    draw(&mut scene, &mut manager, &mut object);
    scene.gpu.release_surface_targets(scene.surface);
    draw(&mut scene, &mut manager, &mut object);
    assert!(scene.gpu.has_surface_targets(scene.surface));
}

// パスの間だけ持つ MSAA の絵（§11 MSAA の絵をパスの間だけ持つ）でも、描かれる物は変わらない
// DrawView が 2 つのサーフェスと、DrawView が 2 つのマスクで、画素を全部比べる
#[test]
fn transient_msaa_draws_the_same() {
    let Some(mut scene) = clip_scene() else { return };
    let msaa = crate::config::AntiAliasing::Msaa { sample_count: 4 };
    scene.gpu.set_anti_aliasing(scene.surface, msaa).unwrap();
    let mask = scene.gpu.create_mask_target(scene.surface);
    let [mut back, mut front, mut mask_a, mut mask_b] = std::array::from_fn(|_| manager_2d(&mut scene));
    let object = |color, position, masked: bool| {
        let mut object = square_object_2d(&scene, color, position);
        object.blend(Blend::Alpha).mask(masked.then_some((mask, false)));
        object
    };
    let mut objects: [Object2D; 4] = [
        object(Color::new(1.0, 0.0, 0.0, 1.0), Vector2f::new(6.0, 3.0), false),
        object(Color::new(0.0, 1.0, 0.0, 0.5), Vector2f::new(20.0, 1.0), true),
        object(Color::WHITE, Vector2f::new(4.0, 8.0), false),
        object(Color::new(1.0, 1.0, 1.0, 0.5), Vector2f::new(30.0, 12.0), false),
    ];
    let transient = wgpu::TextureUsages::TRANSIENT_ATTACHMENT;

    let mut frame = |scene: &mut Scene, clear_color| {
        scene.gpu.begin_frame();
        for (object, manager) in objects.iter_mut().zip([&mut back, &mut front, &mut mask_a, &mut mask_b]) {
            object.begin();
            // 斜めの辺で、輪郭に半端な画素を作る
            for (x, y) in [(3.0, 0.0), (30.0, 7.0), (24.0, 31.0), (0.0, 22.0)] {
                object.vertex(Vertex::new_position_color(x, y, 0.0, 1.0, 1.0, 1.0, 1.0));
            }
            object.end(manager);
        }
        let views = [DrawView::new(&back), DrawView::new(&front)];
        let mask_views = [DrawView::new(&mask_a), DrawView::new(&mask_b)];
        let draw = SurfaceDraw { surface: scene.surface, clear_color, views: &views, masks: &[MaskDraw { target: mask, views: &mask_views }] };
        scene.gpu.end_frame(&mut scene.resources, &[draw], &mut [&mut back, &mut front, &mut mask_a, &mut mask_b]).unwrap();
        (scene.gpu.read_pixels(scene.surface), scene.gpu.msaa_usages(scene.surface).unwrap().contains(transient))
    };

    let (kept, is_transient) = frame(&mut scene, Some(Color::BLACK));
    assert!(!is_transient, "頼まなければ、今まで通り");
    assert!(kept.iter().any(|p| p[0] > 200) && kept.iter().any(|p| p[1] > 60), "2 つとも描けている");

    scene.gpu.set_transient_msaa(scene.surface, true);
    let (merged, is_transient) = frame(&mut scene, Some(Color::BLACK));
    assert!(is_transient);
    assert!(kept == merged, "描いた絵が違います");

    // 消さないフレームは、中身を残すため、メモリに持つ
    assert!(!frame(&mut scene, None).1);
    let (again, is_transient) = frame(&mut scene, Some(Color::BLACK));
    assert!(is_transient && again == kept);
}

// 3D の DrawView は、それぞれの前に深度を消すので、1 つのパスにまとめない
#[test]
fn transient_msaa_keeps_separate_passes_for_3d() {
    let Some(mut scene) = scene(SHADER_3D) else { return };
    scene.gpu.set_anti_aliasing(scene.surface, crate::config::AntiAliasing::Msaa { sample_count: 4 }).unwrap();
    scene.gpu.set_transient_msaa(scene.surface, true);
    let (mut first, mut second) = (manager_3d(&mut scene), manager_3d(&mut scene));

    for count in [1, 2] {
        scene.gpu.begin_frame();
        let views = [DrawView::new(&first), DrawView::new(&second)];
        let draw = SurfaceDraw { surface: scene.surface, clear_color: Some(Color::BLACK), views: &views[..count], masks: &[] };
        scene.gpu.end_frame(&mut scene.resources, &[draw], &mut [&mut first, &mut second]).unwrap();
        let usages = scene.gpu.msaa_usages(scene.surface).unwrap();
        assert_eq!(usages.contains(wgpu::TextureUsages::TRANSIENT_ATTACHMENT), count == 1);
    }
}

// 三角形がとても多くても、パスの間だけ持つ絵で描き切れるか。重いので、いつもは動かさない
// `LONAS_TRIANGLES=8000000 cargo test --release transient_msaa_with_many -- --ignored --nocapture`
#[test]
#[ignore]
fn transient_msaa_with_many_triangles() {
    let count: usize = std::env::var("LONAS_TRIANGLES").ok().and_then(|n| n.parse().ok()).unwrap_or(2_000_000);
    let Some(mut scene) = scene(SHADER_2D) else { return };
    let (width, height) = (2940, 1912);
    let surface = scene.gpu.add_offscreen(width, height);
    scene.gpu.set_anti_aliasing(surface, crate::config::AntiAliasing::Msaa { sample_count: 4 }).unwrap();
    let mut manager = manager_2d(&mut scene);
    let mut object = Object2D::new(&scene.gpu);
    object.memory_update_type(MemoryUpdateType::Dynamic).paint_type(PaintType::Fill).shader(scene.shader).cull_mode(CullMode::None);
    for i in 0..count / 2 {
        let position = Vector2f::new((i * 7919 % width as usize) as f32, (i * 104_729 % height as usize) as f32);
        object.add_instance(Instance2D { position, color: Color::new((i % 7) as f32 / 7.0, (i % 5) as f32 / 5.0, 0.5, 1.0), ..Instance2D::default() });
    }
    let mut frames = Vec::new();

    for transient in [false, true, true] {
        scene.gpu.set_transient_msaa(surface, transient);
        scene.gpu.begin_frame();
        object.begin();
        square_2d(&mut object, 9.5);
        object.end(&mut manager);
        let views = [DrawView::new(&manager)];
        scene.gpu.end_frame(&mut scene.resources, &[SurfaceDraw { surface, clear_color: Some(Color::BLACK), views: &views, masks: &[] }], &mut [&mut manager]).unwrap();
        let begun = std::time::Instant::now();
        frames.push(scene.gpu.read_pixels(surface));
        println!("transient={transient}: {:?}, 描けた画素 {}", begun.elapsed(), frames.last().unwrap().iter().filter(|p| p[2] > 50).count());
    }
    assert!(frames[0] == frames[1] && frames[0] == frames[2], "描いた絵が違います");
}
