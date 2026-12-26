// 画面の外の色の絵・何枚かのテクスチャ・ここまで描いた物の写し（§10 色の絵）のテスト
// Aevon の 04d の 20：横と縦の 2 パスのぼかしを色の絵 2 枚で描けること、UV を大きくずらしても隣の絵が見えないこと

use crate::color::Color;
use crate::config::tests::sample_config;
use crate::config::{CullMode, FilterMode, LonasConfig};
use crate::draw::{Camera2D, DrawManager2D, DrawView};
use crate::gpu::{ColorTargetDraw, ColorTargetId, GpuContext, SurfaceDraw, SurfaceId};
use crate::instance::{Instance2D, Visibility};
use crate::math::Vector2f;
use crate::memory::MemoryUpdateType;
use crate::object::{AddressMode, Object2D, PaintType, TextureBinding};
use crate::resource::{ResourceConfig, ResourceManager, ShaderId};
use crate::vertex::{Vertex, VertexLayout};
use crate::wgsl::STRUCTS;

const SURFACE_SIZE: u32 = 64;

const HEADER: &str = "
@group(0) @binding(0) var<uniform> camera: Camera;
@group(0) @binding(1) var<storage, read> instances: array<Instance2D>;
@group(0) @binding(2) var<storage, read> instance_order: array<u32>;

struct VertexOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) @interpolate(flat) uniform_index: u32,
}

@vertex
fn vs(@location(0) position: vec3<f32>, @location(1) color: vec4<f32>, @location(2) uv: vec2<f32>, @builtin(instance_index) index: u32) -> VertexOut {
    let inst = instances[instance_order[index]];
    let world = position.xy * inst.scale + inst.position;
    return VertexOut(camera.view_projection * vec4(world, 0.0, 1.0), uv, color, inst.uniform_index);
}
";

// 5 画素の箱のぼかし。向きは uniform で渡す（uniform と bind_texture を同じグループで使う）
const BLUR: &str = "
struct Blur { direction: vec2<f32>, _pad: vec2<f32> }
@group(2) @binding(0) var<storage, read> uniforms: array<Blur>;

@fragment
fn fs(in: VertexOut) -> @location(0) vec4<f32> {
    let direction = uniforms[in.uniform_index].direction / lonas_texture_size(0u);
    var sum = vec4(0.0);
    for (var k = -2; k <= 2; k++) {
        sum += lonas_sample(0u, in.uv + direction * f32(k));
    }
    return sum / 5.0;
}
";

const COPY: &str = "
@fragment
fn fs(in: VertexOut) -> @location(0) vec4<f32> { return lonas_sample(0u, in.uv); }
";

// 0 番の赤と緑を入れ替える
const SWAP: &str = "
@fragment
fn fs(in: VertexOut) -> @location(0) vec4<f32> {
    let c = lonas_sample(0u, in.uv);
    return vec4(c.g, c.r, c.b, 1.0);
}
";

const SOLID: &str = "
@fragment
fn fs(in: VertexOut) -> @location(0) vec4<f32> { return in.color; }
";

struct Scene {
    gpu: GpuContext,
    surface: SurfaceId,
    resources: ResourceManager,
    manager: DrawManager2D,
}

fn scene(config: LonasConfig) -> Option<Scene> {
    let texture_atlas = config.texture_atlas;
    let mut gpu = match GpuContext::new_headless(config) {
        Ok(gpu) => gpu,
        Err(error) => {
            eprintln!("GPU を使うテストを飛ばします: {error}");
            return None;
        }
    };
    let surface = gpu.add_offscreen(SURFACE_SIZE, SURFACE_SIZE);
    let resources = ResourceManager::new(ResourceConfig { texture_atlas, ..ResourceConfig::for_tests() });
    let manager = DrawManager2D::new(&mut gpu, Camera2D { position: Vector2f::ZERO, rotation: 0.0, zoom: 1.0 }, VertexLayout::PositionColorUv);

    Some(Scene { gpu, surface, resources, manager })
}

fn shader(scene: &mut Scene, fragment: &str) -> ShaderId {
    let textures = crate::wgsl::textures(&sample_config().bindings);

    scene.resources.register_shader(&format!("{STRUCTS}{textures}{HEADER}{fragment}")).unwrap()
}

fn object(scene: &Scene, shader: ShaderId) -> Object2D {
    let mut object = Object2D::new(&scene.gpu);
    object.memory_update_type(MemoryUpdateType::Dynamic).paint_type(PaintType::Fill).shader(shader).cull_mode(CullMode::None);
    object.add_instance(Instance2D::default());
    object
}

// (x, y) から w × h の四角。uv は u0〜u1・v0〜v1
#[allow(clippy::too_many_arguments)]
fn quad(object: &mut Object2D, manager: &mut DrawManager2D, rect: [f32; 4], uv: [f32; 4], color: [f32; 4]) {
    let [x, y, w, h] = rect;
    let [u0, v0, u1, v1] = uv;
    let [r, g, b, a] = color;

    object.begin();
    for (px, py, u, v) in [(x, y, u0, v0), (x + w, y, u1, v0), (x + w, y + h, u1, v1), (x, y + h, u0, v1)] {
        object.vertex(Vertex::new_position_color_uv(px, py, 0.0, r, g, b, a, u, v));
    }
    object.end(manager);
}

fn at(pixels: &[[u8; 4]], width: u32, x: u32, y: u32) -> [u8; 4] {
    pixels[(y * width + x) as usize]
}

fn assert_near(actual: [u8; 4], expected: [u8; 3], message: &str) {
    let close = actual.iter().zip(expected).all(|(&a, e)| (a as i32 - e as i32).abs() <= 3);
    assert!(close, "{message}: {actual:?} は {expected:?} に近くありません");
}

fn color_draw(target: ColorTargetId, views: &[DrawView]) -> ColorTargetDraw<'_> {
    ColorTargetDraw { target, clear_color: Some(Color::TRANSPARENT), views }
}

#[test]
fn two_pass_blur_through_two_color_targets() {
    let Some(mut scene) = scene(sample_config()) else { return };
    let blur = shader(&mut scene, BLUR);
    let copy = shader(&mut scene, COPY);

    // 16 × 16 の黒の真ん中 (8, 8) に白の 1 画素
    let mut image = vec![0u8; 16 * 16 * 4];
    for pixel in image.chunks_mut(4) {
        pixel[3] = 255;
    }
    image[(8 * 16 + 8) * 4..(8 * 16 + 8) * 4 + 3].fill(255);
    let texture = scene.resources.register_texture_rgba(16, 16, &image).unwrap();

    let horizontal_target = scene.gpu.create_color_target(16, 16);
    let vertical_target = scene.gpu.create_color_target(16, 16);
    assert_eq!(scene.gpu.color_target_size(vertical_target), (16, 16));

    // パス 1：アトラスの絵 → 横のぼかし → 色の絵 1
    let mut horizontal = object(&scene, blur);
    horizontal.target(Some(horizontal_target)).bind_texture(0, Some(TextureBinding::new(texture)));
    horizontal.uniform(&[1.0f32, 0.0, 0.0, 0.0]);
    // パス 2：色の絵 1 → 縦のぼかし → 色の絵 2
    let mut vertical = object(&scene, blur);
    vertical.target(Some(vertical_target)).bind_texture(0, Some(TextureBinding::new(horizontal_target)));
    vertical.uniform(&[0.0f32, 1.0, 0.0, 0.0]);
    // サーフェス：色の絵 2 を 4 倍に広げて写す（1 画素が 4 × 4）
    let mut on_surface = object(&scene, copy);
    on_surface.bind_texture(0, Some(TextureBinding::new(vertical_target).filter(FilterMode::Nearest)));

    scene.gpu.begin_frame();
    quad(&mut horizontal, &mut scene.manager, [0.0, 0.0, 16.0, 16.0], [0.0, 0.0, 1.0, 1.0], [1.0; 4]);
    quad(&mut vertical, &mut scene.manager, [0.0, 0.0, 16.0, 16.0], [0.0, 0.0, 1.0, 1.0], [1.0; 4]);
    quad(&mut on_surface, &mut scene.manager, [0.0, 0.0, 64.0, 64.0], [0.0, 0.0, 1.0, 1.0], [1.0; 4]);

    let views = [DrawView::new(&scene.manager)];
    scene
        .gpu
        .end_frame_with_color_targets(
            &mut scene.resources,
            &[color_draw(horizontal_target, &views), color_draw(vertical_target, &views)],
            &[SurfaceDraw { surface: scene.surface, clear_color: Some(Color::BLACK), views: &views, masks: &[] }],
            &mut [&mut scene.manager],
        )
        .unwrap();

    // 横のぼかし：(6〜10, 8) が 1/5（線形 0.2 → sRGB で 124）
    let first = scene.gpu.read_color_target(horizontal_target);
    assert_near(at(&first, 16, 6, 8), [124, 124, 124], "横のぼかしの左端");
    assert_near(at(&first, 16, 10, 8), [124, 124, 124], "横のぼかしの右端");
    assert_near(at(&first, 16, 11, 8), [0, 0, 0], "横のぼかしの外");
    assert_near(at(&first, 16, 8, 7), [0, 0, 0], "横のぼかしは縦に広がらない");

    // 縦のぼかし：5 × 5 の四角が 1/25（線形 0.04 → sRGB で 56）
    let second = scene.gpu.read_color_target(vertical_target);
    for (x, y) in [(6, 6), (10, 6), (6, 10), (10, 10), (8, 8)] {
        assert_near(at(&second, 16, x, y), [56, 56, 56], &format!("縦のぼかしの ({x}, {y})"));
    }
    for (x, y) in [(5, 8), (11, 8), (8, 5), (8, 11)] {
        assert_near(at(&second, 16, x, y), [0, 0, 0], &format!("ぼかしの外 ({x}, {y})"));
    }

    // 同じフレームのサーフェスで、色の絵 2 を読める
    let surface = scene.gpu.read_pixels(scene.surface);
    assert_near(at(&surface, SURFACE_SIZE, 8 * 4 + 1, 8 * 4 + 1), [56, 56, 56], "サーフェスの真ん中");
    assert_near(at(&surface, SURFACE_SIZE, 11 * 4 + 1, 8 * 4 + 1), [0, 0, 0], "サーフェスのぼかしの外");
}

// UV を大きくずらしても、アトラスで隣にある絵は見えない
#[test]
fn atlas_binding_never_reads_neighbors() {
    let mut config = sample_config();
    // 余白なしで、隣の絵がすぐ横にある
    config.texture_atlas.padding = 0;
    config.texture_atlas.mip_level_count = 1;
    let Some(mut scene) = scene(config) else { return };
    let copy = shader(&mut scene, COPY);
    let red = scene.resources.register_texture_rgba(4, 4, &[255, 0, 0, 255].repeat(16)).unwrap();
    let _green = scene.resources.register_texture_rgba(4, 4, &[0, 255, 0, 255].repeat(16)).unwrap();
    let _blue = scene.resources.register_texture_rgba(4, 4, &[0, 0, 255, 255].repeat(16)).unwrap();

    for mode in [AddressMode::ClampToEdge, AddressMode::Repeat, AddressMode::MirrorRepeat] {
        for filter in [FilterMode::Linear, FilterMode::Nearest] {
            let mut sprite = object(&scene, copy);
            sprite.bind_texture(0, Some(TextureBinding::new(red).address(mode).filter(filter)));

            scene.gpu.begin_frame();
            quad(&mut sprite, &mut scene.manager, [0.0, 0.0, 64.0, 64.0], [-7.3, -5.1, 9.7, 6.4], [1.0; 4]);
            scene
                .gpu
                .end_frame(
                    &mut scene.resources,
                    &[SurfaceDraw { surface: scene.surface, clear_color: Some(Color::BLACK), views: &[DrawView::new(&scene.manager)], masks: &[] }],
                    &mut [&mut scene.manager],
                )
                .unwrap();

            let pixels = scene.gpu.read_pixels(scene.surface);
            for (index, pixel) in pixels.iter().enumerate() {
                assert!(
                    pixel[0] >= 250 && pixel[1] <= 3 && pixel[2] <= 3,
                    "{mode:?} {filter:?}：画素 {index} が赤ではありません（{pixel:?}）。隣の絵が見えています",
                );
            }
        }
    }
}

// 1 枚ずつ置いた絵を bind_texture で読んでも、アトラスに詰めた時と同じ画素になる（拡大・縮小・読み方のどれも）
#[test]
fn separate_textures_are_bound_like_atlas_textures() {
    // 幅も高さもミップマップの揃えの倍数でない、色の変わる絵
    let picture: Vec<u8> = (0..37 * 21u32).flat_map(|i| [(i % 37 * 6) as u8, (i / 37 * 12) as u8, (i * 31 % 256) as u8, 255]).collect();
    let mut results = Vec::new();

    for separate in [None, Some(crate::config::SeparateTextureConfig { min_pixels: 100, max_size: 256 })] {
        let mut config = sample_config();
        config.texture_atlas.separate = separate;
        let Some(mut scene) = scene(config) else { return };
        let copy = shader(&mut scene, COPY);
        let texture = scene.resources.register_texture_rgba(37, 21, &picture).unwrap();
        let mut frames = Vec::new();

        for mode in [AddressMode::ClampToEdge, AddressMode::Repeat, AddressMode::MirrorRepeat] {
            for uv in [[0.0, 0.0, 1.0, 1.0], [0.3, 0.2, 0.5, 0.6], [-2.2, -3.1, 4.7, 5.4]] {
                let mut sprite = object(&scene, copy);
                sprite.bind_texture(0, Some(TextureBinding::new(texture).address(mode)));
                scene.gpu.begin_frame();
                quad(&mut sprite, &mut scene.manager, [0.0, 0.0, 64.0, 64.0], uv, [1.0; 4]);
                scene
                    .gpu
                    .end_frame(
                        &mut scene.resources,
                        &[SurfaceDraw { surface: scene.surface, clear_color: Some(Color::BLACK), views: &[DrawView::new(&scene.manager)], masks: &[] }],
                        &mut [&mut scene.manager],
                    )
                    .unwrap();
                frames.push(scene.gpu.read_pixels(scene.surface));
            }
        }

        assert_eq!(scene.gpu.renderer().atlas().separate_view(texture.slot()).is_some(), separate.is_some());
        results.push(frames);
    }

    let worst = results[0].iter().flatten().zip(results[1].iter().flatten()).flat_map(|(a, b)| a.iter().zip(b).map(|(&a, &b)| a.abs_diff(b))).max();
    // 画像の大きさが違うので、補間の端数の丸めだけは違ってよい
    assert!(worst <= Some(2), "1 枚ずつ置くと画素が変わりました（差 {worst:?}）");
}

// 色の絵の読み方（繰り返す）と、写し（backdrop）を 2 回続けて取れること
#[test]
fn backdrop_copies_what_was_drawn_before() {
    let Some(mut scene) = scene(sample_config()) else { return };
    let solid = shader(&mut scene, SOLID);
    let swap = shader(&mut scene, SWAP);
    let target = scene.gpu.create_color_target(16, 16);

    // 層 0：赤で塗る → 層 1：写しの赤と緑を入れ替えて全体へ（緑）→ 層 2：また入れ替えて左半分へ（赤）
    let mut base = object(&scene, solid);
    base.target(Some(target)).layer(0);
    let mut first = object(&scene, swap);
    first.target(Some(target)).layer(1).backdrop(Some(0));
    let mut second = object(&scene, swap);
    second.target(Some(target)).layer(2).backdrop(Some(0));

    scene.gpu.begin_frame();
    quad(&mut base, &mut scene.manager, [0.0, 0.0, 16.0, 16.0], [0.0, 0.0, 1.0, 1.0], [1.0, 0.0, 0.0, 1.0]);
    quad(&mut first, &mut scene.manager, [0.0, 0.0, 16.0, 16.0], [0.0, 0.0, 1.0, 1.0], [1.0; 4]);
    quad(&mut second, &mut scene.manager, [0.0, 0.0, 8.0, 16.0], [0.0, 0.0, 0.5, 1.0], [1.0; 4]);

    let views = [DrawView::new(&scene.manager)];
    scene
        .gpu
        .end_frame_with_color_targets(
            &mut scene.resources,
            &[ColorTargetDraw { target, clear_color: Some(Color::BLACK), views: &views }],
            &[SurfaceDraw { surface: scene.surface, clear_color: Some(Color::BLACK), views: &views, masks: &[] }],
            &mut [&mut scene.manager],
        )
        .unwrap();

    let pixels = scene.gpu.read_color_target(target);
    assert_near(at(&pixels, 16, 3, 8), [255, 0, 0], "2 回入れ替えた左半分");
    assert_near(at(&pixels, 16, 12, 8), [0, 255, 0], "1 回入れ替えた右半分");
    // サーフェスには何も選んでいないので描かない
    assert_near(at(&scene.gpu.read_pixels(scene.surface), SURFACE_SIZE, 8, 8), [0, 0, 0], "サーフェス");

    // 次のフレーム：消さずに何も描かなければ、中身は残る。サーフェスへ 2 回繰り返して写す
    let copy = shader(&mut scene, COPY);
    let mut repeat = object(&scene, copy);
    repeat.bind_texture(0, Some(TextureBinding::new(target).address(AddressMode::Repeat).filter(FilterMode::Nearest)));

    scene.gpu.begin_frame();
    quad(&mut repeat, &mut scene.manager, [0.0, 0.0, 64.0, 64.0], [0.0, 0.0, 2.0, 2.0], [1.0; 4]);
    let views = [DrawView::new(&scene.manager)];
    scene
        .gpu
        .end_frame_with_color_targets(
            &mut scene.resources,
            &[ColorTargetDraw { target, clear_color: None, views: &views }],
            &[SurfaceDraw { surface: scene.surface, clear_color: Some(Color::BLACK), views: &views, masks: &[] }],
            &mut [&mut scene.manager],
        )
        .unwrap();

    let surface = scene.gpu.read_pixels(scene.surface);
    // 32 画素ごとに、左 16 が赤・右 16 が緑
    for (x, expected) in [(4, [255, 0, 0]), (20, [0, 255, 0]), (36, [255, 0, 0]), (52, [0, 255, 0])] {
        assert_near(at(&surface, SURFACE_SIZE, x, 40), expected, &format!("繰り返した x = {x}"));
    }
}

// サーフェスでは写しを取れない（透明な黒を読む）・描いている色の絵は読めない（透明な黒）。どちらも止まらない
#[test]
fn unsupported_reads_are_transparent() {
    let Some(mut scene) = scene(sample_config()) else { return };
    let copy = shader(&mut scene, COPY);
    let target = scene.gpu.create_color_target(8, 8);
    let removed = scene.gpu.create_color_target(8, 8);
    scene.gpu.remove_color_target(removed);
    assert!(!scene.gpu.is_color_target_valid(removed));

    let mut on_surface = object(&scene, copy);
    on_surface.backdrop(Some(0));
    let mut reads_self = object(&scene, copy);
    reads_self.target(Some(target)).bind_texture(0, Some(TextureBinding::new(target)));
    let mut reads_removed = object(&scene, copy);
    reads_removed.bind_texture(0, Some(TextureBinding::new(removed)));

    scene.gpu.begin_frame();
    quad(&mut on_surface, &mut scene.manager, [0.0, 0.0, 32.0, 64.0], [0.0, 0.0, 1.0, 1.0], [1.0; 4]);
    quad(&mut reads_self, &mut scene.manager, [0.0, 0.0, 8.0, 8.0], [0.0, 0.0, 1.0, 1.0], [1.0; 4]);
    quad(&mut reads_removed, &mut scene.manager, [32.0, 0.0, 32.0, 64.0], [0.0, 0.0, 1.0, 1.0], [1.0; 4]);

    let views = [DrawView::new(&scene.manager)];
    scene
        .gpu
        .end_frame_with_color_targets(
            &mut scene.resources,
            &[ColorTargetDraw { target, clear_color: Some(Color::WHITE), views: &views }],
            &[SurfaceDraw { surface: scene.surface, clear_color: Some(Color::WHITE), views: &views, masks: &[] }],
            &mut [&mut scene.manager],
        )
        .unwrap();

    // 透明な黒を Opaque で書く
    assert_near(at(&scene.gpu.read_color_target(target), 8, 4, 4), [0, 0, 0], "描いている色の絵");
    let surface = scene.gpu.read_pixels(scene.surface);
    assert_near(at(&surface, SURFACE_SIZE, 8, 8), [0, 0, 0], "サーフェスの写し");
    assert_near(at(&surface, SURFACE_SIZE, 40, 8), [0, 0, 0], "消した色の絵");
}

// 3 枚の色の絵を順に写す。1 枚目と 3 枚目は同じテクスチャでも、結果は使い回さない時と同じ
#[test]
fn shared_color_targets_draw_the_same_picture() {
    for shared in [false, true] {
        let Some(mut scene) = scene(sample_config()) else { return };
        let solid = shader(&mut scene, SOLID);
        let swap = shader(&mut scene, SWAP);
        let copy = shader(&mut scene, COPY);
        let targets = [0; 3].map(|_| scene.gpu.create_color_target(8, 8));
        let mut objects = [solid, swap, swap].map(|shader| object(&scene, shader));
        for (at, object) in objects.iter_mut().enumerate() {
            object.target(Some(targets[at]));
            if at > 0 {
                object.bind_texture(0, Some(TextureBinding::new(targets[at - 1])));
            }
        }
        let mut on_surface = object(&scene, copy);
        on_surface.bind_texture(0, Some(TextureBinding::new(targets[2])));

        // 途中のフレームで使い回し始め、最後のフレームでやめる
        for frame in 0..4 {
            if shared && frame == 1 {
                scene.gpu.share_color_target(targets[2], targets[0]);
                assert!(scene.gpu.color_targets_share(targets[0], targets[2]));
                assert!(!scene.gpu.color_targets_share(targets[0], targets[1]));
            }
            if shared && frame == 3 {
                scene.gpu.unshare_color_target(targets[2]);
                assert!(!scene.gpu.color_targets_share(targets[0], targets[2]));
            }

            scene.gpu.begin_frame();
            for object in &mut objects {
                quad(object, &mut scene.manager, [0.0, 0.0, 8.0, 8.0], [0.0, 0.0, 1.0, 1.0], [1.0, 0.0, 0.0, 1.0]);
            }
            quad(&mut on_surface, &mut scene.manager, [0.0, 0.0, 64.0, 64.0], [0.0, 0.0, 1.0, 1.0], [1.0; 4]);

            let views = [DrawView::new(&scene.manager)];
            scene
                .gpu
                .end_frame_with_color_targets(
                    &mut scene.resources,
                    &targets.map(|target| color_draw(target, &views)),
                    &[SurfaceDraw { surface: scene.surface, clear_color: Some(Color::BLACK), views: &views, masks: &[] }],
                    &mut [&mut scene.manager],
                )
                .unwrap();

            assert_near(at(&scene.gpu.read_pixels(scene.surface), SURFACE_SIZE, 32, 32), [255, 0, 0], &format!("使い回し {shared}・フレーム {frame}"));
            assert_near(scene.gpu.read_color_target(targets[1])[0], [0, 255, 0], "間の絵");
        }

        // 元の絵を消しても、使い続けられる
        if shared {
            scene.gpu.share_color_target(targets[2], targets[0]);
            scene.gpu.remove_color_target(targets[0]);
            assert_eq!(scene.gpu.read_color_target(targets[2]).len(), 64);
        }
    }
}

// 描いている色の絵と同じテクスチャの絵は、読めない（透明な黒を読む）
#[test]
fn shared_color_target_is_not_read_while_drawn() {
    let Some(mut scene) = scene(sample_config()) else { return };
    let copy = shader(&mut scene, COPY);
    let targets = [0; 2].map(|_| scene.gpu.create_color_target(8, 8));
    scene.gpu.share_color_target(targets[1], targets[0]);
    let mut reader = object(&scene, copy);
    reader.target(Some(targets[1])).bind_texture(0, Some(TextureBinding::new(targets[0])));

    scene.gpu.begin_frame();
    quad(&mut reader, &mut scene.manager, [0.0, 0.0, 8.0, 8.0], [0.0, 0.0, 1.0, 1.0], [1.0; 4]);
    let views = [DrawView::new(&scene.manager)];
    let draws = [ColorTargetDraw { target: targets[1], clear_color: Some(Color::rgb(1.0, 0.0, 0.0)), views: &views }];
    scene.gpu.end_frame_with_color_targets(&mut scene.resources, &draws, &[], &mut [&mut scene.manager]).unwrap();
}

#[test]
#[should_panic(expected = "大きさが同じ")]
fn sharing_needs_the_same_size() {
    let Some(mut scene) = scene(sample_config()) else { panic!("大きさが同じ（GPU がないため飛ばす）") };
    let (one, other) = (scene.gpu.create_color_target(8, 8), scene.gpu.create_color_target(8, 9));
    scene.gpu.share_color_target(one, other);
}

#[test]
#[should_panic(expected = "同じ色の絵")]
fn same_color_target_twice_panics() {
    let Some(mut scene) = scene(sample_config()) else { panic!("同じ色の絵（GPU がないため飛ばす）") };
    let target = scene.gpu.create_color_target(8, 8);

    scene.gpu.begin_frame();
    let _ = scene.gpu.end_frame_with_color_targets(
        &mut scene.resources,
        &[ColorTargetDraw { target, clear_color: None, views: &[] }, ColorTargetDraw { target, clear_color: None, views: &[] }],
        &[],
        &mut [&mut scene.manager],
    );
}

#[test]
fn textures_wgsl_passes_contract_and_wrong_type_is_rejected() {
    let bindings = sample_config().bindings;
    let mut resources = ResourceManager::new(ResourceConfig::for_tests());
    let textures = crate::wgsl::textures(&bindings);

    assert!(resources.register_shader(&format!("{STRUCTS}{textures}{HEADER}{COPY}")).is_ok());

    // textures の場所に texture_2d_array を置くと約束事に合わない
    let wrong = format!(
        "{STRUCTS}@group({}) @binding({}) var wrong: texture_2d_array<f32>;\n@group(1) @binding(1) var s: sampler;\n{HEADER}
@fragment
fn fs(in: VertexOut) -> @location(0) vec4<f32> {{ return textureSample(wrong, s, in.uv, 0); }}
",
        bindings.textures.group, bindings.textures.binding,
    );
    assert!(resources.register_shader(&wrong).is_err());
}

// 色の絵に描く物は、少なければ CPU が番号のリストを書いて直接描き、多ければ（65 個から）Compute を通す。どちらも同じ絵になる
#[test]
fn color_targets_draw_visible_instances_with_and_without_compute() {
    let Some(mut scene) = scene(sample_config()) else { return };
    let solid = shader(&mut scene, SOLID);
    let target = scene.gpu.create_color_target(8, 2);
    let at_x = |x: f32, visibility| Instance2D { position: Vector2f::new(x, 0.0), visibility, ..Instance2D::default() };
    // 0・1・2 の位置に 3 つ。2 行目は、画面の外に足して 80 個にした物
    let mut rows = Vec::new();

    for (row, extra) in [(0.0, 0), (1.0, 77)] {
        let mut object = Object2D::new(&scene.gpu);
        object.memory_update_type(MemoryUpdateType::Dynamic).paint_type(PaintType::Fill).shader(solid).cull_mode(CullMode::None);
        object.target(Some(target));
        let ids = [0.0, 1.0, 2.0].map(|x| object.add_instance(at_x(x, Visibility::Visible)));
        for _ in 0..extra {
            object.add_instance(at_x(100.0, Visibility::Visible));
        }
        rows.push((object, ids, row));
    }

    // (動かす前の操作, 赤いはずの x)。行を 1 つずつ描き、前のフレームと描き方が変わっても正しいことも確かめる
    for (step, expected) in [[0usize, 1, 2].as_slice(), &[0, 2], &[2, 5], &[0, 1, 2]].into_iter().enumerate() {
        for (object, ids, _) in &mut rows {
            match step {
                1 => object.update_instance(ids[1], at_x(1.0, Visibility::Hidden)),
                2 => object.update_instance(ids[0], at_x(5.0, Visibility::Visible)),
                3 => {
                    object.update_instance(ids[0], at_x(0.0, Visibility::Visible));
                    object.update_instance(ids[1], at_x(1.0, Visibility::Visible));
                }
                _ => {}
            }
        }

        for (object, _, row) in &mut rows {
            scene.gpu.begin_frame();
            quad(object, &mut scene.manager, [0.0, *row, 1.0, 1.0], [0.0; 4], [1.0, 0.0, 0.0, 1.0]);
            let views = [DrawView::new(&scene.manager)];
            scene
                .gpu
                .end_frame_with_color_targets(&mut scene.resources, &[color_draw(target, &views)], &[], &mut [&mut scene.manager])
                .unwrap();

            let pixels = scene.gpu.read_color_target(target);
            let red: Vec<usize> = (0..8).filter(|&x| at(&pixels, 8, x as u32, *row as u32)[0] > 128).collect();
            assert_eq!(red, expected, "{step} 回目の {row} 行目");
        }
    }
}

// バインドグループを使い回しても、結ぶ絵を替えたフレーム・値だけを替えたフレームで正しい絵になる
#[test]
fn changed_bindings_are_not_served_from_the_previous_frame() {
    let Some(mut scene) = scene(sample_config()) else { return };
    let copy = shader(&mut scene, COPY);
    let red = scene.resources.register_texture_rgba(1, 1, &[255, 0, 0, 255]).unwrap();
    let green = scene.resources.register_texture_rgba(1, 1, &[0, 255, 0, 255]).unwrap();
    let sources = [red, green].map(|texture| (scene.gpu.create_color_target(2, 2), texture));
    let mut writers = sources.map(|(target, texture)| {
        let mut writer = object(&scene, copy);
        writer.target(Some(target)).bind_texture(0, Some(TextureBinding::new(texture)));
        writer
    });
    let result = scene.gpu.create_color_target(2, 2);
    let mut reader = object(&scene, copy);
    reader.target(Some(result));

    // (読む絵の番号, 赤の絵の中身を青に替えるか)
    for (frame, (which, blue, expected)) in
        [(0, false, [255, 0, 0]), (0, false, [255, 0, 0]), (1, false, [0, 255, 0]), (0, false, [255, 0, 0]), (0, true, [0, 0, 255])].into_iter().enumerate()
    {
        if blue {
            scene.resources.update_texture_rgba(red, &[0, 0, 255, 255]).unwrap();
        }

        reader.bind_texture(0, Some(TextureBinding::new(sources[which].0)));
        scene.gpu.begin_frame();
        for writer in &mut writers {
            quad(writer, &mut scene.manager, [0.0, 0.0, 2.0, 2.0], [0.0, 0.0, 1.0, 1.0], [1.0; 4]);
        }
        quad(&mut reader, &mut scene.manager, [0.0, 0.0, 2.0, 2.0], [0.0, 0.0, 1.0, 1.0], [1.0; 4]);
        let views = [DrawView::new(&scene.manager)];
        scene
            .gpu
            .end_frame_with_color_targets(
                &mut scene.resources,
                &[color_draw(sources[0].0, &views), color_draw(sources[1].0, &views), color_draw(result, &views)],
                &[],
                &mut [&mut scene.manager],
            )
            .unwrap();

        assert_near(at(&scene.gpu.read_color_target(result), 2, 0, 0), expected, &format!("{frame} フレーム目"));
    }
}

// 斜めの縁の三角（左上の半分）を色の絵に描き、縁の中間の色（赤の 0 と 255 の間）の画素を数える
// with_backdrop なら、その上に写しの赤と緑を 2 回入れ替える物を重ねる（写しを取った後も縁が残るか）
fn partial_edge_pixels(scene: &mut Scene, target: ColorTargetId, with_backdrop: bool) -> usize {
    let solid = shader(scene, SOLID);
    let swap = shader(scene, SWAP);
    let mut triangle = object(scene, solid);
    triangle.target(Some(target)).layer(0);

    scene.gpu.begin_frame();
    triangle.begin();
    for (x, y) in [(0.0, 0.0), (16.0, 0.0), (0.0, 16.0)] {
        triangle.vertex(Vertex::new_position_color_uv(x, y, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0));
    }
    triangle.end(&mut scene.manager);
    let mut swaps = Vec::new();
    if with_backdrop {
        for layer in [1, 2] {
            let mut copy = object(scene, swap);
            copy.target(Some(target)).layer(layer).backdrop(Some(0));
            quad(&mut copy, &mut scene.manager, [0.0, 0.0, 16.0, 16.0], [0.0, 0.0, 1.0, 1.0], [1.0; 4]);
            swaps.push(copy);
        }
    }

    let views = [DrawView::new(&scene.manager)];
    scene
        .gpu
        .end_frame_with_color_targets(
            &mut scene.resources,
            &[ColorTargetDraw { target, clear_color: Some(Color::BLACK), views: &views }],
            &[SurfaceDraw { surface: scene.surface, clear_color: Some(Color::BLACK), views: &views, masks: &[] }],
            &mut [&mut scene.manager],
        )
        .unwrap();

    scene.gpu.read_color_target(target).iter().filter(|pixel| (8..248).contains(&pixel[0])).count()
}

// MSAA の色の絵：縁に中間の色が出る。写し（backdrop）を取った後も残る。数を 1 に戻すと出ない（§10 色の絵のアンチエイリアス）
#[test]
fn multisampled_color_targets_smooth_edges() {
    let Some(mut scene) = scene(sample_config()) else { return };

    let plain = scene.gpu.create_color_target(16, 16);
    assert_eq!(scene.gpu.color_target_samples(plain), 1);
    assert_eq!(partial_edge_pixels(&mut scene, plain, false), 0, "1 サンプルの縁は 0 か 255");

    let smooth = scene.gpu.create_color_target_with_samples(16, 16, 4).expect("4 は必ず使える");
    assert_eq!(scene.gpu.color_target_samples(smooth), 4);
    assert!(partial_edge_pixels(&mut scene, smooth, false) > 8, "4 サンプルの縁に中間の色が無い");
    assert!(partial_edge_pixels(&mut scene, smooth, true) > 8, "写しを取った後の縁に中間の色が無い");

    scene.gpu.set_color_target_samples(smooth, 1).unwrap();
    assert_eq!(scene.gpu.color_target_samples(smooth), 1);
    assert_eq!(partial_edge_pixels(&mut scene, smooth, false), 0, "1 に戻した縁");
}

// 使えない数は UnsupportedSampleCount で、数は替わらない。通した数は描ける
#[test]
fn color_target_samples_are_checked() {
    let Some(mut scene) = scene(sample_config()) else { return };
    let target = scene.gpu.create_color_target(16, 16);

    match scene.gpu.set_color_target_samples(target, 3) {
        Err(crate::error::LonasError::UnsupportedSampleCount { requested: 3, supported }) => assert!(supported.contains(&4)),
        other => panic!("3 サンプルが通った: {other:?}"),
    }
    assert_eq!(scene.gpu.color_target_samples(target), 1);

    for samples in [2, 8, 16] {
        if scene.gpu.set_color_target_samples(target, samples).is_ok() {
            assert!(partial_edge_pixels(&mut scene, target, false) > 4, "{samples} サンプルの縁");
        }
    }
}

// MSAA の色の絵に DrawView を並べても、どの DrawView の物も読む所の絵に出る（まとめるのは最後のパスと、写しの直前だけ）
#[test]
fn msaa_color_target_with_several_views_shows_all_of_them() {
    let Some(mut scene) = scene(sample_config()) else { return };
    let solid = shader(&mut scene, SOLID);
    let mut second = DrawManager2D::new(&mut scene.gpu, Camera2D { position: Vector2f::ZERO, rotation: 0.0, zoom: 1.0 }, VertexLayout::PositionColorUv);
    let target = scene.gpu.create_color_target_with_samples(16, 16, 4).expect("4 は必ず使える");
    let plain = scene.gpu.create_color_target(16, 16);
    let mut results = Vec::new();

    for target in [target, plain] {
        let mut left = object(&scene, solid);
        let mut right = object(&scene, solid);
        left.target(Some(target));
        right.target(Some(target));

        scene.gpu.begin_frame();
        quad(&mut left, &mut scene.manager, [0.0, 0.0, 12.0, 16.0], [0.0, 0.0, 1.0, 1.0], [1.0, 0.0, 0.0, 1.0]);
        quad(&mut right, &mut second, [8.0, 0.0, 8.0, 16.0], [0.0, 0.0, 1.0, 1.0], [0.0, 1.0, 0.0, 1.0]);
        let views = [DrawView::new(&scene.manager), DrawView::new(&second)];
        scene
            .gpu
            .end_frame_with_color_targets(
                &mut scene.resources,
                &[ColorTargetDraw { target, clear_color: Some(Color::BLACK), views: &views }],
                &[],
                &mut [&mut scene.manager, &mut second],
            )
            .unwrap();
        results.push(scene.gpu.read_color_target(target));
    }

    assert_near(at(&results[0], 16, 2, 8), [255, 0, 0], "1 つ目の DrawView");
    assert_near(at(&results[0], 16, 10, 8), [0, 255, 0], "2 つ目の DrawView（1 つ目の上）");
    // 画素の境目に沿った四角のため、MSAA でもアンチエイリアスなしと同じ絵になる
    assert!(results[0] == results[1], "MSAA でまとめた絵が、アンチエイリアスなしと違います");
}
