// 切り取り（§10 切り取り）の確認用：四角・角の丸い四角・マスクで、流れる縞模様を切り取る
// 左：clip_rect（set_scissor_rect）。中：clip_rounded。右：mask（回る星の形）。右下：mask の invert
// スペースキーで、右下の物を DrawManager2D の間で移す（Object2D::release）
// cargo run --example clip

use std::sync::Arc;

mod common;

use lonas::lonas::{
    Blend, Camera2D, Color, CullMode, DrawManager2D, DrawView, GpuContext, Instance2D, MaskDraw, MaskTargetId, MemoryUpdateType, Object2D,
    PaintType, Rect, ResourceManager, RoundedRect, ShaderId, SurfaceDraw, SurfaceId, Vector2f, Vertex, VertexLayout, wgsl,
};
use winit::application::ApplicationHandler;
use winit::event::{ElementState, KeyEvent, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Window, WindowId};

// lonas::wgsl::clip の関数を呼ぶシェーダー。番号は common::config() の BindingConfig と合わせる
const SHADER: &str = "
@group(0) @binding(0) var<uniform> camera: Camera;
@group(0) @binding(1) var<storage, read> instances: array<Instance2D>;
@group(0) @binding(2) var<storage, read> instance_order: array<u32>;

struct VertexOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) color: vec4<f32>,
    // 切り取りの番号は頂点で読み、補間せずに渡す
    @location(1) @interpolate(flat) clip_index: u32,
}

@vertex
fn vs(@location(0) position: vec3<f32>, @location(1) color: vec4<f32>, @builtin(instance_index) index: u32) -> VertexOut {
    let inst = instances[instance_order[index]];
    let c = cos(inst.rotation);
    let s = sin(inst.rotation);
    let local = position.xy * inst.scale;
    let world = vec2(local.x * c - local.y * s, local.x * s + local.y * c) + inst.position;
    return VertexOut(camera.view_projection * vec4(world, 0.0, 1.0), color * inst.color, lonas_clip_index(index));
}

@fragment
fn fs(in: VertexOut) -> @location(0) vec4<f32> {
    return vec4(in.color.rgb, in.color.a * lonas_clip_coverage(in.clip, in.clip_index));
}
";

const PANEL: f32 = 180.0;

fn main() {
    let event_loop = EventLoop::new().unwrap();
    event_loop.run_app(&mut App::default()).unwrap();
}

#[derive(Default)]
struct App {
    state: Option<State>,
}

struct State {
    window: Arc<Window>,
    gpu: GpuContext,
    surface: SurfaceId,
    resources: ResourceManager,
    manager: DrawManager2D,
    // 右下の物を移す先（同じカメラ）
    other_manager: DrawManager2D,
    in_other: bool,
    mask_manager: DrawManager2D,
    mask: MaskTargetId,
    stripes: [Object2D; 4],
    star: Object2D,
    time: f32,
}

fn stripes(gpu: &GpuContext, shader: ShaderId, origin: Vector2f) -> Object2D {
    let mut object = Object2D::new(gpu);
    object.memory_update_type(MemoryUpdateType::Dynamic).paint_type(PaintType::Fill).shader(shader).blend(Blend::Alpha).cull_mode(CullMode::None);
    object.add_instance(Instance2D { position: origin, ..Instance2D::default() });
    object
}

// 幅 PANEL の正方形に、time で流れる斜めの縞を書く
fn write_stripes(object: &mut Object2D, time: f32) {
    let width = 20.0;
    let shift = (time * 40.0) % (width * 2.0);

    for i in -2i32..12 {
        let x = i as f32 * width * 2.0 + shift - PANEL;
        let hue = i.rem_euclid(3) as f32 / 2.0;
        let base = object.get_written_vertex_count() as u32;

        for (dx, y) in [(0.0, 0.0), (width, 0.0), (width + PANEL, PANEL), (PANEL, PANEL)] {
            object.vertex(Vertex::new_position_color(x + dx, y, 0.0, 1.0 - hue, 0.4 + hue * 0.4, hue, 1.0));
        }

        for index in [0, 1, 2, 2, 3, 0] {
            object.index(base + index);
        }
    }
}

impl State {
    fn new(window: Arc<Window>) -> Self {
        let size = window.inner_size();
        let config = common::config();
        let clip = wgsl::clip(&config.bindings);
        let (mut gpu, surface) = GpuContext::new(window.clone(), size.width, size.height, config).unwrap();
        let mut resources = ResourceManager::new(common::resource_config());
        let shader = resources.register_shader(&format!("{}{}{}", wgsl::STRUCTS, clip, SHADER)).unwrap();

        // lonas_clip_coverage を呼ぶので、角の丸い四角とマスクが効く
        assert!(resources.shader_uses_clip(shader));

        let camera = Camera2D { position: Vector2f::ZERO, rotation: 0.0, zoom: 1.0 };
        let manager = DrawManager2D::new(&mut gpu, camera, VertexLayout::PositionColor);
        let other_manager = DrawManager2D::new(&mut gpu, camera, VertexLayout::PositionColor);
        let mask_manager = DrawManager2D::new(&mut gpu, camera, VertexLayout::PositionColor);
        let mask = gpu.create_mask_target(surface);
        let origins = [(20.0, 20.0), (220.0, 20.0), (420.0, 20.0), (420.0, 220.0)].map(|(x, y)| Vector2f::new(x, y));
        let mut stripes = origins.map(|origin| stripes(&gpu, shader, origin));

        // 左：四角。カメラと同じ物差しで、縞の左上 20〜120 の範囲だけ
        stripes[0].clip_rect(Some(Rect::new(40.0, 40.0, 100.0, 140.0)));
        // 中：角の丸い四角 2 つの重なり
        stripes[1].clip_rounded(&[
            RoundedRect::uniform(Rect::new(220.0, 20.0, PANEL, PANEL), 48.0),
            RoundedRect::new(Rect::new(250.0, 50.0, 120.0, 120.0), [60.0, 10.0, 60.0, 10.0]),
        ]);
        // 右：マスクの形の中。右下：形の外
        stripes[2].mask(Some((mask, false)));
        stripes[3].mask(Some((mask, true))).clip_rect(Some(Rect::new(420.0, 220.0, PANEL, PANEL)));

        let mut star = Object2D::new(&gpu);
        star.memory_update_type(MemoryUpdateType::Static).paint_type(PaintType::Fill).shader(shader).cull_mode(CullMode::None);
        // マスクに描く星。上下の右の枠に 1 つずつ
        star.add_instance(Instance2D { position: Vector2f::new(510.0, 110.0), ..Instance2D::default() });
        star.add_instance(Instance2D { position: Vector2f::new(510.0, 310.0), ..Instance2D::default() });

        Self { window, gpu, surface, resources, manager, other_manager, in_other: false, mask_manager, mask, stripes, star, time: 0.0 }
    }

    // 右下の物を、もう一方の DrawManager2D へ移す
    fn toggle(&mut self) {
        self.stripes[3].release();
        self.in_other = !self.in_other;
    }

    fn draw(&mut self) {
        self.time += 1.0 / 60.0;
        self.gpu.begin_frame();

        for (index, stripes) in self.stripes.iter_mut().enumerate() {
            stripes.begin();
            write_stripes(stripes, self.time);

            match index == 3 && self.in_other {
                true => stripes.end(&mut self.other_manager),
                false => stripes.end(&mut self.manager),
            };
        }

        self.star.begin();
        for i in 0..10 {
            let angle = self.time + i as f32 * std::f32::consts::TAU / 10.0;
            let radius = if i % 2 == 0 { 80.0 } else { 35.0 };
            self.star.vertex(Vertex::new_position_color(angle.cos() * radius, angle.sin() * radius, 0.0, 1.0, 1.0, 1.0, 1.0));
        }
        self.star.end(&mut self.mask_manager);

        self.gpu
            .end_frame(
                &mut self.resources,
                &[SurfaceDraw {
                    surface: self.surface,
                    clear_color: Some(Color::rgb(0.1, 0.1, 0.12)),
                    views: &[DrawView::new(&self.manager), DrawView::new(&self.other_manager)],
                    // views より先に、マスクを消してから描く
                    masks: &[MaskDraw { target: self.mask, views: &[DrawView::new(&self.mask_manager)] }],
                }],
                &mut [&mut self.manager, &mut self.other_manager, &mut self.mask_manager],
            )
            .expect("GPU のデバイスが失われました");
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.state.is_none() {
            let attributes = Window::default_attributes().with_title("Lonas: clip");
            self.state = Some(State::new(Arc::new(event_loop.create_window(attributes).unwrap())));
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let Some(state) = &mut self.state else { return };

        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => state.gpu.resize(state.surface, size.width, size.height),
            WindowEvent::KeyboardInput { event: KeyEvent { logical_key: Key::Named(NamedKey::Space), state: ElementState::Pressed, .. }, .. } => {
                state.toggle()
            }
            WindowEvent::RedrawRequested => {
                state.draw();
                state.window.request_redraw();
            }
            _ => {}
        }
    }
}
