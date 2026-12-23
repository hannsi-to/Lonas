// Object と DrawManager のテスト（段階 5 の終わりの条件）。GPU がない環境では飛ばす

use std::panic::{AssertUnwindSafe, catch_unwind};

use super::*;
use crate::config::LonasConfig;
use crate::config::tests::sample_config;
use crate::draw::{Camera2D, Camera3D, HeapRequest, SpaceKind};
use crate::vertex::{Vertex, VertexLayout};
use crate::draw::DrawView;
use crate::gpu::{SurfaceDraw, SurfaceId, heap::Heap};
use crate::math::Quaternion;
use crate::resource::{ResourceConfig, ResourceManager};

// headless() が最初に足す描画先。end_frame に渡す
fn surface(gpu: &GpuContext) -> SurfaceId {
    gpu.surface_id_for_test(0)
}

fn headless(config: LonasConfig) -> Option<GpuContext> {
    match GpuContext::new_headless(config) {
        Ok(mut gpu) => {
            let added = gpu.add_offscreen(4, 4);
            assert_eq!(added, surface(&gpu));
            Some(gpu)
        }
        Err(error) => {
            eprintln!("GPU を使うテストを飛ばします: {error}");
            None
        }
    }
}

fn camera_2d() -> Camera2D {
    Camera2D { position: Vector2f::ZERO, rotation: 0.0, zoom: 1.0 }
}

fn camera_3d() -> Camera3D {
    Camera3D {
        position: Vector3f::ZERO,
        rotation: Quaternion::IDENTITY,
        projection_mode: crate::draw::ProjectionMode::Perspective,
        fov_y: 1.0,
        near: 0.1,
        far: 100.0,
    }
}

fn end_frame(gpu: &mut GpuContext, resources: &mut ResourceManager, manager: &mut DrawManager2D) {
    let surface = surface(gpu);
    gpu.end_frame(resources, &[SurfaceDraw { surface, clear_color: None, views: &[DrawView::new(&*manager)], masks: &[] }], &mut [manager]).unwrap();
}

fn triangle(object: &mut Object2D, x: f32) {
    object.vertex(Vertex::new_position_color(x, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0));
    object.vertex(Vertex::new_position_color(x + 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0));
    object.vertex(Vertex::new_position_color(x, 1.0, 0.0, 0.0, 0.0, 1.0, 1.0));
}

fn new_triangle(gpu: &GpuContext, update: MemoryUpdateType) -> Object2D {
    let mut object = Object2D::new(gpu);
    object.memory_update_type(update).paint_type(PaintType::Fill);
    object.add_instance(Instance2D::default());
    object
}

// Write の要求の（位置、バイト数）。位置は要素の数
fn writes(manager: &DrawManager2D, space: SpaceKind) -> Vec<(u64, u64)> {
    manager
        .core
        .heap_requests
        .iter()
        .filter_map(|request| match request {
            HeapRequest::Write { space: s, offset, range, .. } if *s == space => Some((*offset, range.end - range.start)),
            _ => None,
        })
        .collect()
}

// GPU 上のヒープから、その Object の頂点の領域を読み戻す
fn read_vertices(gpu: &GpuContext, heap: &Heap, object: &Object2D, layout: VertexLayout) -> Vec<u8> {
    let [vertex, ..] = object.core.handles().expect("領域が確保されていません");
    let kind = SpaceKind::Vertex(layout);

    heap.read(gpu.device(), gpu.queue(), kind, heap.offset(kind, vertex), object.core.vertices().len() as u64)
}

fn expected_vertices(object: &Object2D, layout: VertexLayout) -> Vec<u8> {
    let mut bytes = vec![0; object.core.vertices().len() * layout.stride()];

    for (vertex, dst) in object.core.vertices().iter().zip(bytes.chunks_exact_mut(layout.stride())) {
        vertex.write_packed(layout, dst);
    }

    bytes
}

fn panic_message(f: impl FnOnce()) -> String {
    let error = catch_unwind(AssertUnwindSafe(f)).expect_err("panic しませんでした");

    error
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| error.downcast_ref::<&str>().map(|s| s.to_string()))
        .unwrap_or_default()
}

// Vertex をそのまま受け取り、2D でも z は渡したとおりに使う（§1 頂点の入力）
#[test]
fn vertex_struct_is_stored_as_given() {
    let Some(mut gpu) = headless(sample_config()) else { return };
    let mut manager = DrawManager2D::new(&mut gpu, camera_2d(), VertexLayout::PositionColorUv);
    let mut object = new_triangle(&gpu, MemoryUpdateType::Dynamic);
    let vertices = [
        Vertex { x: 1.0, y: 2.0, z: 0.5, r: 1.0, a: 1.0, u: 0.25, ..Default::default() },
        Vertex::new_position_color_uv(3.0, 4.0, -0.5, 0.0, 1.0, 0.0, 1.0, 1.0, 0.0),
        Vertex { x: 5.0, y: 6.0, a: 1.0, ..Default::default() },
    ];

    gpu.begin_frame();
    object.begin();
    for vertex in vertices {
        object.vertex(vertex);
    }
    object.end(&mut manager);

    assert_eq!(object.core.vertices(), vertices);
}

#[test]
fn only_changed_vertices_are_written() {
    let Some(mut gpu) = headless(sample_config()) else { return };
    let mut resources = ResourceManager::new(ResourceConfig::for_tests());
    let mut manager = DrawManager2D::new(&mut gpu, camera_2d(), VertexLayout::PositionColor);
    let mut object = new_triangle(&gpu, MemoryUpdateType::Dynamic);
    let stride = VertexLayout::PositionColor.stride() as u64;
    let vertices = SpaceKind::Vertex(VertexLayout::PositionColor);

    // 初回はすべてを転送する
    gpu.begin_frame();
    object.begin();
    triangle(&mut object, 0.0);
    object.end(&mut manager);
    assert_eq!(writes(&manager, vertices), vec![(0, 3 * stride)]);
    assert_eq!(writes(&manager, SpaceKind::Index).len(), 1);
    end_frame(&mut gpu, &mut resources, &mut manager);

    // 同じ値なら転送しない
    gpu.begin_frame();
    object.begin();
    triangle(&mut object, 0.0);
    object.end(&mut manager);
    assert!(manager.core.heap_requests.is_empty());
    assert_eq!(manager.core.draw_commands.len(), 1);
    end_frame(&mut gpu, &mut resources, &mut manager);

    // 2 番目の頂点だけ変えると、その範囲だけ転送する
    gpu.begin_frame();
    object.begin();
    object.vertex(Vertex::new_position_color(0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0));
    object.vertex(Vertex::new_position_color(5.0, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0));
    object.vertex(Vertex::new_position_color(0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 1.0));
    object.end(&mut manager);
    assert_eq!(writes(&manager, vertices), vec![(1, stride)]);
    // Fill は位置が変わると作り直すが、三角形のつなぎ方が同じならインデックスは送らない
    assert!(writes(&manager, SpaceKind::Index).is_empty());
    end_frame(&mut gpu, &mut resources, &mut manager);
}

#[test]
fn heap_contents_match_cpu_copy_after_growth_and_compaction() {
    let mut config = sample_config();
    // Dynamic を小さくして拡張を起こし、しきい値 0 で穴ができるたびに詰め直す
    config.memory.vertex.dynamic_initial_capacity = 64;
    config.memory.vertex.static_capacity = 4096;
    config.static_compaction_threshold = 0.0;

    let Some(mut gpu) = headless(config) else { return };
    let mut resources = ResourceManager::new(ResourceConfig::for_tests());
    let layout = VertexLayout::PositionColor;
    let mut manager = DrawManager2D::new(&mut gpu, camera_2d(), layout);
    let mut statics: Vec<Object2D> = (0..3).map(|_| new_triangle(&gpu, MemoryUpdateType::Static)).collect();
    let mut dynamic = new_triangle(&gpu, MemoryUpdateType::Dynamic);

    for frame in 0..6 {
        gpu.begin_frame();

        for (i, object) in statics.iter_mut().enumerate() {
            // 2 フレーム目に真ん中を Dynamic にし、Static 領域に穴を作る（次の end_frame で詰め直す）
            if frame == 2 && i == 1 {
                object.memory_update_type(MemoryUpdateType::Dynamic);
            }

            object.begin();
            triangle(object, i as f32 * 10.0);
            object.end(&mut manager);
        }

        // Dynamic の頂点数を毎フレーム増やし、確保し直しと拡張を起こす
        dynamic.begin();
        // 円周上に並べ、どのフレームでも凸多角形にする
        let count = 3 + frame * 6;
        for i in 0..count {
            let angle = std::f32::consts::TAU * i as f32 / count as f32;
            dynamic.vertex(Vertex::new_position_color(10.0 * angle.cos(), 10.0 * angle.sin() + frame as f32, 0.0, 0.5, 0.5, 0.5, 1.0));
        }
        dynamic.end(&mut manager);

        end_frame(&mut gpu, &mut resources, &mut manager);

        for object in statics.iter().chain([&dynamic]) {
            assert_eq!(read_vertices(&gpu, gpu.heap(), object, layout), expected_vertices(object, layout), "フレーム {frame}");
        }
    }
}

#[test]
fn reclaimed_object_is_uploaded_again() {
    let mut config = sample_config();
    config.gc_unused_frames = 2;

    let Some(mut gpu) = headless(config) else { return };
    let mut resources = ResourceManager::new(ResourceConfig::for_tests());
    let layout = VertexLayout::PositionColor;
    let mut manager = DrawManager2D::new(&mut gpu, camera_2d(), layout);
    let mut object = new_triangle(&gpu, MemoryUpdateType::Static);

    gpu.begin_frame();
    object.begin();
    triangle(&mut object, 0.0);
    object.end(&mut manager);
    end_frame(&mut gpu, &mut resources, &mut manager);
    let first = object.core.handles().unwrap();

    // 2 フレーム end しないと回収される
    for _ in 0..2 {
        gpu.begin_frame();
        end_frame(&mut gpu, &mut resources, &mut manager);
    }

    // 頂点は変わっていないが、確保し直してすべてを転送する
    gpu.begin_frame();
    object.begin();
    triangle(&mut object, 0.0);
    object.end(&mut manager);

    let allocations = manager.core.heap_requests.iter().filter(|r| matches!(r, HeapRequest::Allocate { .. })).count();
    assert_eq!(allocations, 3);
    assert_ne!(object.core.handles().unwrap(), first);
    end_frame(&mut gpu, &mut resources, &mut manager);
    assert_eq!(read_vertices(&gpu, gpu.heap(), &object, layout), expected_vertices(&object, layout));
}

// end_frame に渡さない間の DrawManager* の領域は回収しない。戻ってきたときに古いハンドルで描いて panic しない
#[test]
fn paused_manager_is_not_collected() {
    let mut config = sample_config();
    config.gc_unused_frames = 2;

    let Some(mut gpu) = headless(config) else { return };
    let mut resources = ResourceManager::new(ResourceConfig::for_tests());
    let layout = VertexLayout::PositionColor;
    let mut paused = DrawManager2D::new(&mut gpu, camera_2d(), layout);
    let mut other = DrawManager2D::new(&mut gpu, camera_2d(), layout);
    let mut object = new_triangle(&gpu, MemoryUpdateType::Static);

    gpu.begin_frame();
    object.begin();
    triangle(&mut object, 0.0);
    object.end(&mut paused);
    end_frame(&mut gpu, &mut resources, &mut paused);
    let first = object.core.handles().unwrap();

    // 別の DrawManager* だけを渡すフレームが gc_unused_frames を超えて続く
    for _ in 0..3 {
        gpu.begin_frame();
        end_frame(&mut gpu, &mut resources, &mut other);
    }

    gpu.begin_frame();
    object.begin();
    triangle(&mut object, 0.0);
    object.end(&mut paused);
    end_frame(&mut gpu, &mut resources, &mut paused);
    assert_eq!(object.core.handles().unwrap(), first);
    assert_eq!(read_vertices(&gpu, gpu.heap(), &object, layout), expected_vertices(&object, layout));

    // 渡されるようになれば、いつもどおり回収する
    for _ in 0..2 {
        gpu.begin_frame();
        end_frame(&mut gpu, &mut resources, &mut paused);
    }

    gpu.begin_frame();
    object.begin();
    triangle(&mut object, 0.0);
    object.end(&mut paused);
    assert_ne!(object.core.handles().unwrap(), first);
    end_frame(&mut gpu, &mut resources, &mut paused);
    assert_eq!(read_vertices(&gpu, gpu.heap(), &object, layout), expected_vertices(&object, layout));
}

#[test]
fn dropped_object_is_freed_at_end_frame() {
    let Some(mut gpu) = headless(sample_config()) else { return };
    let mut resources = ResourceManager::new(ResourceConfig::for_tests());
    let layout = VertexLayout::PositionColor;
    let mut manager = DrawManager2D::new(&mut gpu, camera_2d(), layout);
    let mut object = new_triangle(&gpu, MemoryUpdateType::Static);

    gpu.begin_frame();
    object.begin();
    triangle(&mut object, 0.0);
    object.end(&mut manager);
    let [vertex, index, instance] = object.core.handles().unwrap();
    // end したフレームのうちに捨てても、そのフレームの描画の後で解放する
    drop(object);
    end_frame(&mut gpu, &mut resources, &mut manager);

    let heap = gpu.heap();
    assert!(!heap.contains(SpaceKind::Vertex(layout), vertex));
    assert!(!heap.contains(SpaceKind::Index, index));
    assert!(!heap.contains(SpaceKind::Instance2D, instance));
}

#[test]
fn dropping_reclaimed_object_clears_the_record() {
    let mut config = sample_config();
    config.gc_unused_frames = 2;

    let Some(mut gpu) = headless(config) else { return };
    let mut resources = ResourceManager::new(ResourceConfig::for_tests());
    let mut manager = DrawManager2D::new(&mut gpu, camera_2d(), VertexLayout::PositionColor);
    let mut object = new_triangle(&gpu, MemoryUpdateType::Static);

    gpu.begin_frame();
    object.begin();
    triangle(&mut object, 0.0);
    object.end(&mut manager);
    end_frame(&mut gpu, &mut resources, &mut manager);

    for _ in 0..2 {
        gpu.begin_frame();
        end_frame(&mut gpu, &mut resources, &mut manager);
    }

    assert_eq!(manager.core.reclaimed_len(), 3);
    // 回収済みの Object を捨てると、回収の記録が消える（ヒープは二重に解放しない）
    drop(object);
    gpu.begin_frame();
    end_frame(&mut gpu, &mut resources, &mut manager);
    assert_eq!(manager.core.reclaimed_len(), 0);
}

#[test]
fn indices_come_from_paint_type_or_index_calls() {
    let Some(mut gpu) = headless(sample_config()) else { return };
    let mut resources = ResourceManager::new(ResourceConfig::for_tests());
    let mut manager = DrawManager2D::new(&mut gpu, camera_2d(), VertexLayout::Position);
    let mut object = Object2D::new(&gpu);
    object.memory_update_type(MemoryUpdateType::Dynamic).paint_type(PaintType::Fill);
    object.add_instance(Instance2D::default());

    gpu.begin_frame();
    object.begin();
    for (x, y) in [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)] {
        object.vertex(Vertex::new_position(x, y, 0.0));
    }
    object.end(&mut manager);
    // Fill は正方形を三角形 2 つに分け、4 頂点をすべて使う
    let mut used = object.core.index_values().to_vec();
    used.sort_unstable();
    used.dedup();
    assert_eq!((object.core.index_values().len(), used), (6, vec![0, 1, 2, 3]));
    end_frame(&mut gpu, &mut resources, &mut manager);

    // index() を呼んだフレームはそちらを使う
    gpu.begin_frame();
    object.begin();
    for (x, y) in [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)] {
        object.vertex(Vertex::new_position(x, y, 0.0));
    }
    object.index(3).index(2).index(1);
    object.end(&mut manager);
    assert_eq!(object.core.index_values(), [3, 2, 1]);
    end_frame(&mut gpu, &mut resources, &mut manager);
}

#[test]
fn staging_chunks_are_reused() {
    let Some(mut gpu) = headless(sample_config()) else { return };
    let mut resources = ResourceManager::new(ResourceConfig::for_tests());
    let mut manager = DrawManager2D::new(&mut gpu, camera_2d(), VertexLayout::PositionColor);
    let mut object = new_triangle(&gpu, MemoryUpdateType::Dynamic);

    for frame in 0..4 {
        gpu.begin_frame();
        object.begin();
        triangle(&mut object, frame as f32);
        object.end(&mut manager);
        end_frame(&mut gpu, &mut resources, &mut manager);
        // map し直しを待つ（実際のアプリでは、次以降のフレームの end_frame で終わったことが分かる）
        let _ = gpu.device().poll(wgpu::PollType::wait_indefinitely());
    }

    // map し直しが終わっていれば、毎フレーム書いてもチャンクは 1 つを使い回す
    let (active, free, in_flight) = manager.core.staging.chunk_counts();
    assert_eq!(active + free + in_flight, 1);

    // 待たない場合は、CPU が GPU より先に進んだフレームの数だけチャンクが要る（GPU の混み具合で変わる）
    for frame in 0..300 {
        gpu.begin_frame();
        object.begin();
        triangle(&mut object, frame as f32);
        object.end(&mut manager);
        end_frame(&mut gpu, &mut resources, &mut manager);
    }

    // GPU が追いついた後は、新しいチャンクを作らずに使い回す（増え続けない）
    let _ = gpu.device().poll(wgpu::PollType::wait_indefinitely());
    let (active, free, in_flight) = manager.core.staging.chunk_counts();
    let total = active + free + in_flight;

    for frame in 0..50 {
        gpu.begin_frame();
        object.begin();
        triangle(&mut object, frame as f32);
        object.end(&mut manager);
        end_frame(&mut gpu, &mut resources, &mut manager);
        let _ = gpu.device().poll(wgpu::PollType::wait_indefinitely());
    }

    let (active, free, in_flight) = manager.core.staging.chunk_counts();
    assert_eq!(active + free + in_flight, total, "GPU が追いついた後にチャンクが増えました");
}

// Object* の識別子は new の時に配られ、別の GpuContext の Object* とも重ならない（§2 Object* の識別子）
// テスト用の GpuContext は生きている間ロックを持つため、1 つ目を drop してから 2 つ目を作る
#[test]
fn object_ids_are_unique_across_gpu_contexts() {
    let Some(first) = headless(sample_config()) else { return };
    let mut a = Object2D::new(&first);
    let c = Object3D::new(&first);
    let instance = a.add_instance(Instance2D::default());
    let (a_id, c_id) = (a.id(), c.id());

    // 描いても変わらない。InstanceId から持ち主が分かる
    assert_eq!(a.id(), a_id);
    assert_eq!(instance.object(), a_id);
    assert_ne!(a_id, c_id);
    assert!(a_id < c_id);

    // drop しても番号は使い回さない
    drop(a);
    drop(c);
    drop(first);

    let Some(second) = headless(sample_config()) else { return };
    let b = Object2D::new(&second);

    assert!(b.id() > c_id);
    assert_ne!(b.id(), a_id);
    assert_ne!(instance.object(), b.id());
}

#[cfg(feature = "text")]
#[test]
fn text_object_id_matches_object_id() {
    use crate::text::TextObject;

    fn id_of<T: TextObject>(object: &T) -> ObjectId {
        object.id()
    }

    let Some(gpu) = headless(sample_config()) else { return };
    let object_2d = Object2D::new(&gpu);
    let object_3d = Object3D::new(&gpu);

    assert_eq!(id_of(&object_2d), object_2d.id());
    assert_eq!(id_of(&object_3d), object_3d.id());
}

// get_ の関数は、設定の関数で指定した値と、最後の end の時点の頂点・インデックスを返す（§11 Object の状態の取得）
#[test]
fn getters_return_current_state() {
    let Some(mut gpu) = headless(sample_config()) else { return };
    let mut manager = DrawManager2D::new(&mut gpu, camera_2d(), VertexLayout::Position);
    let mut object = Object2D::new(&gpu);

    // 一度も指定していない設定は None
    assert_eq!(object.get_paint_type(), None);
    assert_eq!(object.get_blend(), None);
    assert_eq!(object.get_cull_mode(), None);
    assert_eq!(object.get_memory_update_type(), None);
    assert_eq!(object.get_camera(), None);
    assert_eq!(object.get_shader(), None);
    assert_eq!(object.get_texture(), None);
    assert_eq!(object.get_layer(), None);
    assert_eq!(object.get_bounding_circle(), None);
    assert_eq!(object.get_uniform::<[f32; 4]>(), None);
    assert_eq!(object.get_instance_count(), 0);

    let camera = manager.default_camera_id();
    object
        .memory_update_type(MemoryUpdateType::Dynamic)
        .paint_type(PaintType::Fill)
        .blend(crate::config::Blend::Alpha)
        .cull_mode(crate::config::CullMode::None)
        .camera(camera)
        .layer(3)
        .bounding_circle(Vector2f::new(1.0, 2.0), 5.0)
        .uniform(&[0.5f32, 0.25, 1.0, 1.0]);

    assert_eq!(object.get_paint_type(), Some(PaintType::Fill));
    assert_eq!(object.get_blend(), Some(crate::config::Blend::Alpha));
    assert_eq!(object.get_cull_mode(), Some(crate::config::CullMode::None));
    assert_eq!(object.get_memory_update_type(), Some(MemoryUpdateType::Dynamic));
    assert_eq!(object.get_camera(), Some(camera));
    assert_eq!(object.get_layer(), Some(3));
    assert_eq!(object.get_bounding_circle(), Some((Vector2f::new(1.0, 2.0), 5.0)));
    assert_eq!(object.get_uniform::<[f32; 4]>(), Some([0.5, 0.25, 1.0, 1.0]));
    // 型の大きさが違えば panic
    assert!(panic_message(|| { object.get_uniform::<[f32; 2]>(); }).contains("get_uniform"));

    // インスタンス。削除したインスタンスは数に入らず、取得すると panic（update_instance と同じ）
    let a = object.add_instance(Instance2D { rotation: 1.0, ..Instance2D::default() });
    let b = object.add_instance(Instance2D::default());
    object.update_instance(b, Instance2D { rotation: 2.0, ..Instance2D::default() });
    assert_eq!(object.get_instance(a).rotation, 1.0);
    assert_eq!(object.get_instance(b).rotation, 2.0);
    object.remove_instance(a);
    assert_eq!(object.get_instance_count(), 1);
    assert!(panic_message(|| { object.get_instance(a); }).contains("削除済み"));

    // 頂点とインデックスは、最後の end の時点の値。index() を呼ばなかった形は Fill で作ったもの
    gpu.begin_frame();
    object.begin();
    triangle(&mut object, 0.0);
    object.end(&mut manager);
    assert_eq!(object.get_vertices().len(), 3);
    assert_eq!(object.get_vertices()[1].x, 1.0);
    let mut indices = object.get_indices().to_vec();
    indices.sort_unstable();
    assert_eq!(indices, [0, 1, 2]);
}

// begin〜end の途中で、そのフレームに書いた頂点・index() の数を取得できる（§11 Object の状態の取得）
#[test]
fn written_counts_during_frame() {
    let Some(mut gpu) = headless(sample_config()) else { return };
    let mut resources = ResourceManager::new(ResourceConfig::for_tests());
    let mut manager = DrawManager2D::new(&mut gpu, camera_2d(), VertexLayout::Position);
    let mut object = Object2D::new(&gpu);
    object.memory_update_type(MemoryUpdateType::Dynamic).paint_type(PaintType::Fill);
    object.add_instance(Instance2D::default());
    let square = |object: &mut Object2D, left: f32| {
        for (x, y) in [(left, 0.0), (left + 1.0, 0.0), (left + 1.0, 1.0), (left, 1.0)] {
            object.vertex(Vertex::new_position(x, y, 0.0));
        }
    };

    assert_eq!((object.get_written_vertex_count(), object.get_written_index_count()), (0, 0));

    gpu.begin_frame();
    object.begin();
    square(&mut object, 0.0);
    object.index(0).index(1).index(2).index(2).index(3).index(0);
    assert_eq!((object.get_written_vertex_count(), object.get_written_index_count()), (4, 6));

    // 2 つ目の形の番号は、それまでに書いた頂点の数から始まる
    object.begin_shape();
    let base = object.get_written_vertex_count() as u32;
    square(&mut object, 5.0);
    for i in [0, 1, 2, 2, 3, 0] {
        object.index(base + i);
    }
    assert_eq!((object.get_written_vertex_count(), object.get_written_index_count()), (8, 12));
    object.end(&mut manager);
    assert_eq!(object.get_indices(), [0, 1, 2, 2, 3, 0, 4, 5, 6, 6, 7, 4]);
    // end の後も次の begin までは同じ値
    assert_eq!((object.get_written_vertex_count(), object.get_written_index_count()), (8, 12));
    end_frame(&mut gpu, &mut resources, &mut manager);

    // begin で 0 に戻る
    gpu.begin_frame();
    object.begin();
    assert_eq!((object.get_written_vertex_count(), object.get_written_index_count()), (0, 0));
}

#[test]
fn object_3d_bounding_sphere_getter() {
    let Some(gpu) = headless(sample_config()) else { return };
    let mut object = Object3D::new(&gpu);

    assert_eq!(object.get_bounding_sphere(), None);
    object.bounding_sphere(Vector3f::new(1.0, 2.0, 3.0), 4.0);
    assert_eq!(object.get_bounding_sphere(), Some((Vector3f::new(1.0, 2.0, 3.0), 4.0)));
}

// 形ごとに、index() を呼んだ形はそのインデックス、呼ばなかった形は paint_type で作る（§10 インデックス）
#[test]
fn index_and_automatic_shapes_can_be_mixed() {
    let Some(mut gpu) = headless(sample_config()) else { return };
    let mut resources = ResourceManager::new(ResourceConfig::for_tests());
    let mut manager = DrawManager2D::new(&mut gpu, camera_2d(), VertexLayout::Position);
    let mut object = Object2D::new(&gpu);
    object.memory_update_type(MemoryUpdateType::Dynamic).paint_type(PaintType::Fill);
    object.add_instance(Instance2D::default());

    // 正方形 2 つ。first / second が true の形は index() で指定する（番号は Object 全体の通し番号）
    let draw = |gpu: &mut GpuContext, object: &mut Object2D, manager: &mut DrawManager2D, first: bool, second: bool| {
        gpu.begin_frame();
        object.begin();
        for (shape, left) in [(0, 0.0), (1, 200.0)] {
            if shape == 1 {
                object.begin_shape();
            }
            for (x, y) in [(left, 0.0), (left + 100.0, 0.0), (left + 100.0, 100.0), (left, 100.0)] {
                object.vertex(Vertex::new_position(x, y, 0.0));
            }
            if [first, second][shape] {
                let base = shape as u32 * 4;
                for i in [0, 1, 2, 2, 3, 0] {
                    object.index(base + i);
                }
            }
        }
        object.end(manager);
    };
    let uses_only = |indices: &[u32], range: std::ops::Range<u32>| indices.iter().all(|i| range.contains(i));

    // 1 つ目は index()、2 つ目は Fill で自動
    draw(&mut gpu, &mut object, &mut manager, true, false);
    let indices = object.core.index_values().to_vec();
    assert_eq!(indices[..6], [0, 1, 2, 2, 3, 0]);
    assert_eq!(indices.len(), 12);
    assert!(uses_only(&indices[6..], 4..8));
    end_frame(&mut gpu, &mut resources, &mut manager);

    // 同じなら何も送らない
    draw(&mut gpu, &mut object, &mut manager, true, false);
    assert!(manager.core.heap_requests.is_empty());
    end_frame(&mut gpu, &mut resources, &mut manager);

    // 2 つ目も index() にすると、書いたとおりになる
    draw(&mut gpu, &mut object, &mut manager, true, true);
    assert_eq!(object.core.index_values(), [0, 1, 2, 2, 3, 0, 4, 5, 6, 6, 7, 4]);
    end_frame(&mut gpu, &mut resources, &mut manager);

    // 1 つ目の index() をやめると、1 つ目を自動で作る
    draw(&mut gpu, &mut object, &mut manager, false, true);
    let indices = object.core.index_values().to_vec();
    assert!(uses_only(&indices[..6], 0..4));
    assert_eq!(indices[6..], [4, 5, 6, 6, 7, 4]);
    end_frame(&mut gpu, &mut resources, &mut manager);
}

// Stroke の Object でも、index() を呼んだ形はそのインデックス、呼ばなかった形は線で描く（§10 インデックス）
// index() は元の頂点を指すため、元の頂点の後ろに線の頂点を続けて送る
#[test]
fn stroke_and_index_shapes_can_be_mixed() {
    let Some(mut gpu) = headless(sample_config()) else { return };
    let mut resources = ResourceManager::new(ResourceConfig::for_tests());
    let mut manager = DrawManager2D::new(&mut gpu, camera_2d(), VertexLayout::Position);
    let mut object = Object2D::new(&gpu);
    let stroke = PaintType::Stroke { line_width: 2.0, joint_type: crate::object::JointType::Miter, strip: false, dash: None };
    object.memory_update_type(MemoryUpdateType::Dynamic).paint_type(stroke);
    object.add_instance(Instance2D::default());

    let draw = |gpu: &mut GpuContext, object: &mut Object2D, manager: &mut DrawManager2D, with_index: bool| {
        gpu.begin_frame();
        object.begin();
        triangle(object, 0.0);
        if with_index {
            object.index(0).index(1).index(2);
        }
        object.begin_shape();
        triangle(object, 5.0);
        object.end(manager);
    };

    // 1 つ目は index() の三角形、2 つ目は線（閉じた輪郭：3 辺と 3 つの角）
    draw(&mut gpu, &mut object, &mut manager, true);
    let uploaded = object.core.uploaded_vertices().to_vec();
    assert_eq!(uploaded[..6], *object.core.vertices());
    assert!(uploaded.len() > 6);
    assert_eq!(object.core.index_values()[..3], [0, 1, 2]);
    // 線のインデックスは、元の頂点の後ろの線の頂点だけを指す
    assert!(object.core.index_values()[3..].iter().all(|&i| i >= 6 && (i as usize) < uploaded.len()));
    assert_eq!(object.core.index_values().len(), 3 + (3 * 2 + 3 * 2) * 3);
    end_frame(&mut gpu, &mut resources, &mut manager);

    // 同じなら何も送らない
    draw(&mut gpu, &mut object, &mut manager, true);
    assert!(manager.core.heap_requests.is_empty());
    end_frame(&mut gpu, &mut resources, &mut manager);

    // index() をやめると、2 つとも線になり、元の頂点は送らない
    // （最初は「元の 6 頂点 + 三角形 1 つ分の線の頂点」、今は「三角形 2 つ分の線の頂点」）
    let line_vertices = uploaded.len() - 6;
    draw(&mut gpu, &mut object, &mut manager, false);
    assert_eq!(object.core.uploaded_vertices().len(), 2 * line_vertices);
    assert!(object.core.index_values().iter().all(|&i| (i as usize) < object.core.uploaded_vertices().len()));
    assert_eq!(object.core.index_values().len(), 2 * (3 * 2 + 3 * 2) * 3);
}

// 形の区切りが変われば、頂点が同じでもインデックスを作り直す（§10 形の区切り）
#[test]
fn indices_follow_shape_breaks() {
    let Some(mut gpu) = headless(sample_config()) else { return };
    let mut resources = ResourceManager::new(ResourceConfig::for_tests());
    let mut manager = DrawManager2D::new(&mut gpu, camera_2d(), VertexLayout::Position);
    let mut object = Object2D::new(&gpu);
    object.memory_update_type(MemoryUpdateType::Dynamic).paint_type(PaintType::Fill);
    object.add_instance(Instance2D::default());

    // 凸六角形。区切らなければ 1 つの形、3 頂点目で区切れば三角形 2 つ
    let hexagon = [(0.0, 0.0), (2.0, 0.0), (3.0, 1.0), (2.0, 2.0), (0.0, 2.0), (-1.0, 1.0)];
    let draw = |gpu: &mut GpuContext, object: &mut Object2D, manager: &mut DrawManager2D, split: Option<usize>| {
        gpu.begin_frame();
        object.begin();
        for (i, &(x, y)) in hexagon.iter().enumerate() {
            if Some(i) == split {
                object.begin_shape();
            }
            object.vertex(Vertex::new_position(x, y, 0.0));
        }
        object.end(manager);
    };
    let sorted = |object: &Object2D| {
        let mut indices: Vec<Vec<u32>> = object.core.index_values().chunks(3).map(|t| { let mut t = t.to_vec(); t.sort_unstable(); t }).collect();
        indices.sort();
        indices
    };

    // 区切らなければ 6 頂点の 1 つの形（三角形 4 つ）
    draw(&mut gpu, &mut object, &mut manager, None);
    assert_eq!(object.core.index_values().len(), 4 * 3);
    end_frame(&mut gpu, &mut resources, &mut manager);

    // 3 頂点ずつに区切ると、三角形 2 つ。頂点は送り直さない
    draw(&mut gpu, &mut object, &mut manager, Some(3));
    assert_eq!(sorted(&object), [vec![0, 1, 2], vec![3, 4, 5]]);
    assert!(!writes(&manager, SpaceKind::Index).is_empty());
    assert!(writes(&manager, SpaceKind::Vertex(VertexLayout::Position)).is_empty());
    end_frame(&mut gpu, &mut resources, &mut manager);

    // 同じ区切りなら作り直さない
    draw(&mut gpu, &mut object, &mut manager, Some(3));
    assert!(manager.core.heap_requests.is_empty());
    end_frame(&mut gpu, &mut resources, &mut manager);
}

// 穴の区切りが変われば、頂点が同じでもインデックスを作り直す（§10 穴のある多角形）
#[test]
fn polygon_indices_follow_hole_boundaries() {
    let Some(mut gpu) = headless(sample_config()) else { return };
    let mut resources = ResourceManager::new(ResourceConfig::for_tests());
    let mut manager = DrawManager2D::new(&mut gpu, camera_2d(), VertexLayout::Position);
    let mut object = Object2D::new(&gpu);
    object.memory_update_type(MemoryUpdateType::Dynamic).paint_type(PaintType::Fill);
    object.add_instance(Instance2D::default());

    // 外周 0〜10 の正方形と、穴 4〜6 の正方形。hole_start 個目の頂点から穴にする
    let corners = [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0), (4.0, 4.0), (6.0, 4.0), (6.0, 6.0), (4.0, 6.0)];
    let draw = |gpu: &mut GpuContext, object: &mut Object2D, manager: &mut DrawManager2D, hole_start: usize| {
        gpu.begin_frame();
        object.begin();
        for (i, &(x, y)) in corners.iter().enumerate() {
            if i == hole_start {
                object.begin_hole();
            }
            object.vertex(Vertex::new_position(x, y, 0.0));
        }
        object.end(manager);
    };

    draw(&mut gpu, &mut object, &mut manager, 4);
    // 頂点 8 個・穴 1 つなら三角形は 8 + 2 - 2 = 8 個
    assert_eq!(object.core.index_values().len(), 8 * 3);
    end_frame(&mut gpu, &mut resources, &mut manager);

    draw(&mut gpu, &mut object, &mut manager, 4);
    assert!(manager.core.heap_requests.is_empty());
    end_frame(&mut gpu, &mut resources, &mut manager);

    // (4, 4) を外周に移す（外周 5 点のへこんだ形と、三角形の穴）。頂点は同じでもインデックスを作り直す
    let before = object.core.index_values().to_vec();
    draw(&mut gpu, &mut object, &mut manager, 5);
    assert!(!writes(&manager, SpaceKind::Index).is_empty());
    assert_ne!(object.core.index_values(), before);
    assert!(writes(&manager, SpaceKind::Vertex(VertexLayout::Position)).is_empty());
    end_frame(&mut gpu, &mut resources, &mut manager);
}

// Stroke は作った頂点を送り、変わった位置だけを送り直す。Stroke をやめたら元の頂点をすべて送り直す（§10 線：Stroke）
#[test]
fn stroke_uploads_generated_vertices_and_switches_back() {
    let Some(mut gpu) = headless(sample_config()) else { return };
    let mut resources = ResourceManager::new(ResourceConfig::for_tests());
    let layout = VertexLayout::PositionColor;
    let mut manager = DrawManager2D::new(&mut gpu, camera_2d(), layout);
    let vertices = SpaceKind::Vertex(layout);
    let stride = layout.stride() as u64;
    let stroke = |line_width| PaintType::Stroke { line_width, joint_type: crate::object::JointType::Miter, strip: true, dash: None };
    let mut object = Object2D::new(&gpu);
    object.memory_update_type(MemoryUpdateType::Dynamic).paint_type(stroke(2.0));
    object.add_instance(Instance2D::default());

    // 直角に曲がる 3 点。辺の四角形 2 つ（頂点 8 個）と Miter の角（頂点 4 個）
    let draw = |gpu: &mut GpuContext, object: &mut Object2D, manager: &mut DrawManager2D, last_red: f32| {
        gpu.begin_frame();
        object.begin();
        object.vertex(Vertex::new_position_color(0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0));
        object.vertex(Vertex::new_position_color(10.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0));
        object.vertex(Vertex::new_position_color(10.0, 10.0, 0.0, last_red, 1.0, 1.0, 1.0));
        object.end(manager);
    };
    let read_back = |gpu: &GpuContext, object: &Object2D| {
        let [vertex, ..] = object.core.handles().unwrap();
        gpu.heap().read(gpu.device(), gpu.queue(), vertices, gpu.heap().offset(vertices, vertex), object.core.uploaded_vertices().len() as u64)
    };
    let expected = |object: &Object2D| {
        let uploaded = object.core.uploaded_vertices();
        let mut bytes = vec![0; uploaded.len() * layout.stride()];
        for (vertex, dst) in uploaded.iter().zip(bytes.chunks_exact_mut(layout.stride())) {
            vertex.write_packed(layout, dst);
        }
        bytes
    };

    draw(&mut gpu, &mut object, &mut manager, 1.0);
    assert_eq!(object.core.uploaded_vertices().len(), 12);
    assert_eq!(writes(&manager, vertices), vec![(0, 12 * stride)]);
    end_frame(&mut gpu, &mut resources, &mut manager);
    assert_eq!(read_back(&gpu, &object), expected(&object));

    // 同じ点なら作り直さず、何も送らない
    draw(&mut gpu, &mut object, &mut manager, 1.0);
    assert!(manager.core.heap_requests.is_empty());
    end_frame(&mut gpu, &mut resources, &mut manager);

    // 終点の色だけ変えると、2 本目の辺の終点側の 2 頂点だけを送る
    draw(&mut gpu, &mut object, &mut manager, 0.0);
    assert_eq!(writes(&manager, vertices), vec![(6, 2 * stride)]);
    assert!(writes(&manager, SpaceKind::Index).is_empty());
    end_frame(&mut gpu, &mut resources, &mut manager);
    assert_eq!(read_back(&gpu, &object), expected(&object));

    // 太さを変えると位置がすべて変わるが、三角形のつなぎ方は同じなのでインデックスは送らない
    object.paint_type(stroke(4.0));
    draw(&mut gpu, &mut object, &mut manager, 0.0);
    assert_eq!(writes(&manager, vertices), vec![(0, 12 * stride)]);
    assert!(writes(&manager, SpaceKind::Index).is_empty());
    end_frame(&mut gpu, &mut resources, &mut manager);

    // Stroke をやめたら、元の 3 頂点をすべて送り直す
    object.paint_type(PaintType::Fill);
    draw(&mut gpu, &mut object, &mut manager, 0.0);
    assert_eq!(object.core.uploaded_vertices(), object.core.vertices());
    assert_eq!(writes(&manager, vertices), vec![(0, 3 * stride)]);
    end_frame(&mut gpu, &mut resources, &mut manager);
    assert_eq!(read_back(&gpu, &object), expected(&object));
}

// デバイスが失われたフレームでも、DrawManager* の描画コマンドは片付け、次のフレームで使えるようにする
#[test]
fn draw_commands_are_cleared_when_device_is_lost() {
    let Some(mut gpu) = headless(sample_config()) else { return };
    let mut resources = ResourceManager::new(ResourceConfig::for_tests());
    let mut manager = DrawManager2D::new(&mut gpu, camera_2d(), VertexLayout::Position);
    let mut object = new_triangle(&gpu, MemoryUpdateType::Dynamic);

    gpu.simulate_device_lost("テストで失わせた");

    for _ in 0..2 {
        gpu.begin_frame();
        object.begin();
        triangle(&mut object, 0.0);
        object.end(&mut manager);
        assert_eq!(manager.core.draw_commands.len(), 1);

        let surface = surface(&gpu);
        let result = gpu.end_frame(&mut resources, &[SurfaceDraw { surface, clear_color: None, views: &[DrawView::new(&manager)], masks: &[] }], &mut [&mut manager]);
        assert!(matches!(result, Err(crate::error::LonasError::DeviceLost { .. })));
        assert!(manager.core.draw_commands.is_empty());
    }
}

#[test]
fn misuse_panics() {
    let Some(mut gpu) = headless(sample_config()) else { return };
    let mut resources = ResourceManager::new(ResourceConfig::for_tests());
    let mut manager = DrawManager2D::new(&mut gpu, camera_2d(), VertexLayout::Position);
    let mut other_manager = DrawManager2D::new(&mut gpu, camera_2d(), VertexLayout::Position);

    // フレーム外の begin
    let mut object = new_triangle(&gpu, MemoryUpdateType::Dynamic);
    assert!(panic_message(|| { object.begin(); }).contains("フレーム外"));

    gpu.begin_frame();

    // begin を呼ばずに end
    let mut object = new_triangle(&gpu, MemoryUpdateType::Dynamic);
    assert!(panic_message(|| { object.end(&mut manager); }).contains("begin を呼ばずに"));

    // 1 フレームに 2 回 begin
    let mut object = new_triangle(&gpu, MemoryUpdateType::Dynamic);
    object.begin();
    assert!(panic_message(|| { object.begin(); }).contains("begin が 1 フレームに 2 回"));

    // 1 フレームに 2 回 end
    let mut object = new_triangle(&gpu, MemoryUpdateType::Dynamic);
    object.begin();
    triangle(&mut object, 0.0);
    object.end(&mut manager);
    assert!(panic_message(|| { object.end(&mut manager); }).contains("end が 1 フレームに 2 回"));

    // memory_update_type を呼ばずに end
    let mut object = Object2D::new(&gpu);
    object.begin();
    assert!(panic_message(|| { object.end(&mut manager); }).contains("memory_update_type()"));

    // index も paint_type も呼ばずに end
    let mut object = Object2D::new(&gpu);
    object.memory_update_type(MemoryUpdateType::Dynamic).begin();
    object.vertex(Vertex::new_position(0.0, 0.0, 0.0));
    assert!(panic_message(|| { object.end(&mut manager); }).contains("index() も paint_type() も"));

    // 別の DrawManager の CameraId
    let mut object = new_triangle(&gpu, MemoryUpdateType::Dynamic);
    object.camera(other_manager.default_camera_id()).begin();
    assert!(panic_message(|| { object.end(&mut manager); }).contains("別の DrawManager の CameraId"));

    // 削除済みの CameraId
    let removed = manager.add_camera(camera_2d());
    manager.remove_camera(removed);
    let mut object = new_triangle(&gpu, MemoryUpdateType::Dynamic);
    object.camera(removed).begin();
    assert!(panic_message(|| { object.end(&mut manager); }).contains("削除済みの CameraId"));

    // 初回とは別の DrawManager に渡す
    let mut object = new_triangle(&gpu, MemoryUpdateType::Dynamic);
    object.begin();
    triangle(&mut object, 0.0);
    object.end(&mut other_manager);
    end_frame(&mut gpu, &mut resources, &mut manager);
    gpu.begin_frame();
    object.begin();
    assert!(panic_message(|| { object.end(&mut manager); }).contains("別の DrawManager に渡されました"));

    // 前のフレームで使った DrawManager を end_frame に渡さなかった（other_manager は上で渡していない）
    let mut object = new_triangle(&gpu, MemoryUpdateType::Dynamic);
    object.begin();
    triangle(&mut object, 0.0);
    assert!(panic_message(|| { object.end(&mut other_manager); }).contains("end_frame に渡されていません"));
}

#[test]
fn static_object_cannot_change_vertex_count() {
    let Some(mut gpu) = headless(sample_config()) else { return };
    let mut resources = ResourceManager::new(ResourceConfig::for_tests());
    let mut manager = DrawManager2D::new(&mut gpu, camera_2d(), VertexLayout::Position);
    let mut object = new_triangle(&gpu, MemoryUpdateType::Static);

    gpu.begin_frame();
    object.begin();
    triangle(&mut object, 0.0);
    object.end(&mut manager);
    end_frame(&mut gpu, &mut resources, &mut manager);

    gpu.begin_frame();
    object.begin();
    triangle(&mut object, 0.0);
    object.begin_shape();
    triangle(&mut object, 5.0);
    assert!(panic_message(|| { object.end(&mut manager); }).contains("memory_update_type(Dynamic)"));
}

#[test]
fn draw_manager_3d_accepts_object_3d() {
    let Some(mut gpu) = headless(sample_config()) else { return };
    let mut resources = ResourceManager::new(ResourceConfig::for_tests());
    let mut manager = DrawManager3D::new(&mut gpu, camera_3d(), VertexLayout::PositionColorUvNormal);
    let mut object = Object3D::new(&gpu);
    object.memory_update_type(MemoryUpdateType::Static).paint_type(PaintType::Fill);
    let id = object.add_instance(Instance3D::default());

    gpu.begin_frame();
    object.begin();
    for (x, z) in [(0.0, 0.0), (0.0, 1.0), (1.0, 1.0), (1.0, 0.0)] {
        object.vertex(Vertex::new_position(x, 0.0, z));
    }
    object.end(&mut manager);
    assert_eq!(object.core.index_values().len(), 6);
    assert_eq!(manager.core.draw_commands[0].instance_count, 1);
    let surface = surface(&gpu);
    gpu.end_frame(&mut resources, &[SurfaceDraw { surface, clear_color: None, views: &[DrawView::new(&manager)], masks: &[] }], &mut [&mut manager]).unwrap();

    object.remove_instance(id);
    gpu.begin_frame();
    object.begin();
    for (x, z) in [(0.0, 0.0), (0.0, 1.0), (1.0, 1.0), (1.0, 0.0)] {
        object.vertex(Vertex::new_position(x, 0.0, z));
    }
    object.end(&mut manager);
    // インスタンスが 0 個なら描かない
    assert!(manager.core.draw_commands.is_empty());
}

// keep は前に end した時のまま描く。書き直さないので転送しない（§2 前のフレームのまま描く）
#[test]
fn keep_draws_previous_frame_without_uploading() {
    let Some(mut gpu) = headless(sample_config()) else { return };
    let mut resources = ResourceManager::new(ResourceConfig::for_tests());
    let layout = VertexLayout::PositionColor;
    let mut manager = DrawManager2D::new(&mut gpu, camera_2d(), layout);
    let stroke = PaintType::Stroke { line_width: 2.0, joint_type: crate::object::JointType::Miter, strip: true, dash: None };

    // Fill の三角形・Stroke の線・index() で書いた形と自動の形を混ぜた物
    let mut fill = new_triangle(&gpu, MemoryUpdateType::Static);
    let mut line = new_triangle(&gpu, MemoryUpdateType::Dynamic);
    line.paint_type(stroke);
    let mut mixed = new_triangle(&gpu, MemoryUpdateType::Dynamic);

    gpu.begin_frame();
    fill.begin();
    triangle(&mut fill, 0.0);
    fill.end(&mut manager);
    line.begin();
    triangle(&mut line, 2.0);
    line.end(&mut manager);
    mixed.begin();
    triangle(&mut mixed, 4.0);
    mixed.index(0).index(2).index(1);
    mixed.begin_shape();
    triangle(&mut mixed, 6.0);
    mixed.end(&mut manager);
    end_frame(&mut gpu, &mut resources, &mut manager);

    let before: Vec<_> = [&fill, &line, &mixed].iter().map(|o| (o.core.handles(), o.core.index_values().to_vec(), o.core.uploaded_vertices().to_vec())).collect();

    for _ in 0..3 {
        gpu.begin_frame();
        fill.keep(&mut manager);
        line.keep(&mut manager);
        mixed.keep(&mut manager);
        assert!(manager.core.heap_requests.is_empty(), "{:?}", manager.core.heap_requests);
        assert_eq!(manager.core.draw_commands.len(), 3);
        end_frame(&mut gpu, &mut resources, &mut manager);
    }

    let after: Vec<_> = [&fill, &line, &mixed].iter().map(|o| (o.core.handles(), o.core.index_values().to_vec(), o.core.uploaded_vertices().to_vec())).collect();
    assert_eq!(after, before);
    assert_eq!(read_vertices(&gpu, gpu.heap(), &fill, layout), expected_vertices(&fill, layout));

    // keep の後も、begin から書けば今までどおり差分だけを送る
    gpu.begin_frame();
    fill.begin();
    triangle(&mut fill, 0.0);
    fill.end(&mut manager);
    assert!(manager.core.heap_requests.is_empty());
    end_frame(&mut gpu, &mut resources, &mut manager);
}

// keep の前に変えた設定は、end と同じく反映する
#[test]
fn keep_applies_setting_changes() {
    let Some(mut gpu) = headless(sample_config()) else { return };
    let mut resources = ResourceManager::new(ResourceConfig::for_tests());
    let mut manager = DrawManager2D::new(&mut gpu, camera_2d(), VertexLayout::PositionColor);
    let mut object = new_triangle(&gpu, MemoryUpdateType::Dynamic);

    gpu.begin_frame();
    object.begin();
    triangle(&mut object, 0.0);
    object.end(&mut manager);
    end_frame(&mut gpu, &mut resources, &mut manager);

    gpu.begin_frame();
    object.add_instance(Instance2D::default());
    object.blend(crate::config::Blend::Alpha);
    object.keep(&mut manager);
    assert!(writes(&manager, SpaceKind::Vertex(VertexLayout::PositionColor)).is_empty());
    assert!(writes(&manager, SpaceKind::Index).is_empty());
    assert!(!manager.core.heap_requests.is_empty());
    assert_eq!(manager.core.draw_commands[0].instance_count, 2);
    assert_eq!(manager.core.draw_commands[0].settings.blend, crate::config::Blend::Alpha);
    end_frame(&mut gpu, &mut resources, &mut manager);
}

// keep は GC に使っていると伝える。回収された後の keep は、確保し直してすべてを送る（§6 回収の通知）
#[test]
fn keep_prevents_collection_and_reuploads_after_it() {
    let mut config = sample_config();
    config.gc_unused_frames = 2;

    let Some(mut gpu) = headless(config) else { return };
    let mut resources = ResourceManager::new(ResourceConfig::for_tests());
    let layout = VertexLayout::PositionColor;
    let mut manager = DrawManager2D::new(&mut gpu, camera_2d(), layout);
    let mut object = new_triangle(&gpu, MemoryUpdateType::Static);

    gpu.begin_frame();
    object.begin();
    triangle(&mut object, 0.0);
    object.end(&mut manager);
    end_frame(&mut gpu, &mut resources, &mut manager);
    let first = object.core.handles().unwrap();

    // gc_unused_frames を超えて keep だけを呼んでも回収されない
    for _ in 0..5 {
        gpu.begin_frame();
        object.keep(&mut manager);
        end_frame(&mut gpu, &mut resources, &mut manager);
    }
    assert_eq!(object.core.handles().unwrap(), first);

    // 呼ばないフレームが続くと回収され、次の keep で確保し直してすべてを送る
    for _ in 0..2 {
        gpu.begin_frame();
        end_frame(&mut gpu, &mut resources, &mut manager);
    }

    gpu.begin_frame();
    object.keep(&mut manager);
    let allocations = manager.core.heap_requests.iter().filter(|r| matches!(r, HeapRequest::Allocate { .. })).count();
    assert_eq!(allocations, 3);
    assert_ne!(object.core.handles().unwrap(), first);
    end_frame(&mut gpu, &mut resources, &mut manager);
    assert_eq!(read_vertices(&gpu, gpu.heap(), &object, layout), expected_vertices(&object, layout));
}

#[test]
fn keep_misuse_panics() {
    let Some(mut gpu) = headless(sample_config()) else { return };
    let mut resources = ResourceManager::new(ResourceConfig::for_tests());
    let mut manager = DrawManager2D::new(&mut gpu, camera_2d(), VertexLayout::PositionColor);
    let mut other_manager = DrawManager2D::new(&mut gpu, camera_2d(), VertexLayout::PositionColor);

    // フレーム外
    let mut object = new_triangle(&gpu, MemoryUpdateType::Dynamic);
    assert!(panic_message(|| { object.keep(&mut manager); }).contains("フレーム外"));

    gpu.begin_frame();

    // begin を呼んだフレームに keep
    let mut object = new_triangle(&gpu, MemoryUpdateType::Dynamic);
    object.begin();
    assert!(panic_message(|| { object.keep(&mut manager); }).contains("begin を呼んだ Object の keep"));

    // 1 フレームに 2 回 keep
    let mut object = new_triangle(&gpu, MemoryUpdateType::Dynamic);
    object.keep(&mut manager);
    assert!(panic_message(|| { object.keep(&mut manager); }).contains("begin を呼んだ Object の keep"));

    // 初回とは別の DrawManager に keep
    let mut moved = new_triangle(&gpu, MemoryUpdateType::Dynamic);
    moved.begin();
    triangle(&mut moved, 0.0);
    moved.end(&mut manager);

    // begin だけして end しなかったフレームの後に keep
    let mut unfinished = new_triangle(&gpu, MemoryUpdateType::Dynamic);
    unfinished.begin();
    triangle(&mut unfinished, 0.0);
    end_frame(&mut gpu, &mut resources, &mut manager);

    gpu.begin_frame();
    assert!(panic_message(|| { moved.keep(&mut other_manager); }).contains("別の DrawManager に渡されました"));
    assert!(panic_message(|| { unfinished.keep(&mut manager); }).contains("end を呼ばなかった Object の keep"));
}

// ResourceConfig::bindings は LonasConfig::bindings と同じ値にする（§11 ResourceManager）
#[test]
fn end_frame_rejects_different_resource_bindings() {
    let Some(mut gpu) = headless(sample_config()) else { return };
    let mut config = ResourceConfig::for_tests();
    config.bindings.uniform.binding += 10;
    let mut resources = ResourceManager::new(config);
    let mut manager = DrawManager2D::new(&mut gpu, camera_2d(), VertexLayout::PositionColor);

    gpu.begin_frame();
    assert!(panic_message(|| end_frame(&mut gpu, &mut resources, &mut manager)).contains("ResourceConfig::bindings"));
}

// staging バッファのチャンクの大きさは書く量に合わせる。使わなくなったチャンクは手放す（§6 転送：使わないチャンクを手放す）
#[test]
fn staging_chunks_start_small_and_idle_ones_are_released() {
    let Some(mut gpu) = headless(sample_config()) else { return };
    let mut resources = ResourceManager::new(ResourceConfig::for_tests());
    let mut manager = DrawManager2D::new(&mut gpu, camera_2d(), VertexLayout::PositionColor);
    let mut object = new_triangle(&gpu, MemoryUpdateType::Dynamic);
    let chunk_size = gpu.config().staging_chunk_size;
    let unused_frames = gpu.config().gc_unused_frames;
    let mut frame = |gpu: &mut GpuContext, manager: &mut DrawManager2D, object: Option<(&mut Object2D, f32)>, extra: &[usize]| {
        gpu.begin_frame();
        if let Some((object, x)) = object {
            object.begin();
            triangle(object, x);
            object.end(manager);
        }
        for &bytes in extra {
            manager.core.staging.write(&vec![0; bytes]);
        }
        end_frame(gpu, &mut resources, manager);
        let _ = gpu.device().poll(wgpu::PollType::wait_indefinitely());
    };

    // 少ししか書かない DrawManager は、staging_chunk_size（1 MiB）より小さいチャンク 1 つで済む
    frame(&mut gpu, &mut manager, Some((&mut object, 0.0)), &[]);
    assert_eq!(manager.core.staging.total_bytes(), 64 << 10);
    assert!(manager.core.staging.total_bytes() < chunk_size);

    // 1 つのチャンクに収まらない量を書いたフレームは、ここまでに書いた量の 2 倍が入るチャンクを足す（上限は staging_chunk_size）
    frame(&mut gpu, &mut manager, Some((&mut object, 1.0)), &[48 << 10; 4]);
    let (active, free, in_flight) = manager.core.staging.chunk_counts();
    assert_eq!(active + free + in_flight, 3);
    assert_eq!(manager.core.staging.total_bytes(), (64 + 128 + 512) << 10);

    // 同じ量を書く次のフレームからは、その量が入るチャンク 1 つで済む（新しく作らない）
    frame(&mut gpu, &mut manager, Some((&mut object, 2.0)), &[48 << 10; 4]);
    assert_eq!(manager.core.staging.total_bytes(), (64 + 128 + 512) << 10);
    // 使ったのは 1 つだけ（map し直している途中）
    assert_eq!(manager.core.staging.chunk_counts(), (0, 2, 1));

    frame(&mut gpu, &mut manager, None, &[(3 << 20) + 4]);
    assert!(manager.core.staging.total_bytes() > 3 << 20, "チャンクより大きい書き込みは、専用のチャンクに入る");

    // 少ししか書かないフレームが続くと、使わなかったチャンクを手放す。使っているチャンクは残る
    for index in 0..2 * unused_frames {
        frame(&mut gpu, &mut manager, Some((&mut object, index as f32)), &[]);
    }
    let (active, free, in_flight) = manager.core.staging.chunk_counts();
    assert_eq!(active + free + in_flight, 1, "使わなかったチャンクが残っています");
    assert_eq!(manager.core.staging.total_bytes(), 64 << 10, "一度だけ要った大きいチャンクが残っています");

    // 何も書かないフレームが続くと、すべて手放す。次に書く時は、また小さいチャンクから
    for _ in 0..unused_frames + 2 {
        frame(&mut gpu, &mut manager, None, &[]);
    }
    assert_eq!(manager.core.staging.total_bytes(), 0);
    frame(&mut gpu, &mut manager, Some((&mut object, 5.0)), &[]);
    assert_eq!(manager.core.staging.total_bytes(), 64 << 10);
}

// release_staging_buffers は、いつ呼んでも描く物を変えない（§6 転送：使わないチャンクを手放す）
#[test]
fn release_staging_buffers_keeps_pending_writes() {
    let Some(mut gpu) = headless(sample_config()) else { return };
    let mut resources = ResourceManager::new(ResourceConfig::for_tests());
    let mut manager = DrawManager2D::new(&mut gpu, camera_2d(), VertexLayout::PositionColor);
    let mut object = new_triangle(&gpu, MemoryUpdateType::Dynamic);

    // フレームの外：map し直している途中のチャンクも、空きのチャンクも手放す
    gpu.begin_frame();
    object.begin();
    triangle(&mut object, 0.0);
    object.end(&mut manager);
    end_frame(&mut gpu, &mut resources, &mut manager);
    assert_eq!(manager.core.staging.chunk_counts(), (0, 0, 1));
    manager.release_staging_buffers();
    manager.release_staging_buffers();
    assert_eq!(manager.core.staging.chunk_counts(), (0, 0, 0));
    assert_eq!(manager.core.staging.total_bytes(), 0);

    // end の後・end_frame の前：このフレームの書き込みは残り、ヒープに届く
    gpu.begin_frame();
    object.begin();
    triangle(&mut object, 7.0);
    object.end(&mut manager);
    manager.release_staging_buffers();
    assert_eq!(manager.core.staging.chunk_counts(), (1, 0, 0));
    end_frame(&mut gpu, &mut resources, &mut manager);
    assert_eq!(read_vertices(&gpu, gpu.heap(), &object, VertexLayout::PositionColor), expected_vertices(&object, VertexLayout::PositionColor));

    // 手放した後のフレームも、いつも通り書ける
    let _ = gpu.device().poll(wgpu::PollType::wait_indefinitely());
    manager.release_staging_buffers();
    gpu.begin_frame();
    object.begin();
    triangle(&mut object, 9.0);
    object.end(&mut manager);
    end_frame(&mut gpu, &mut resources, &mut manager);
    assert_eq!(read_vertices(&gpu, gpu.heap(), &object, VertexLayout::PositionColor), expected_vertices(&object, VertexLayout::PositionColor));
}
