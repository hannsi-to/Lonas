// 外の GPU の絵（§11 外の GPU の絵）の確認用：3840×2160 の BGRA の IOSurface を、CPU で写さずに毎フレーム差し替えて描く
// cargo run --release --example external_texture
// 動画の代わりに、模様の違う IOSurface を 3 枚用意し、順に使う（AVFoundation の CVPixelBuffer の代わり）
// 3 つの道を 600 フレームずつ動かし、1 フレームの CPU の時間を比べる
//   external：import_external_image + update_external_texture（CPU を通らない）
//   bgra    ：IOSurface を CPU で読み、update_texture_bgra（並べ替えなし・転送あり）
//   rgba    ：IOSurface を CPU で読み、BGRA → RGBA に並べ替えて update_texture_rgba（今の Aevon と同じ）
// macOS 以外では何もしない

#[cfg(target_vendor = "apple")]
mod common;

#[cfg(not(target_vendor = "apple"))]
fn main() {
    println!("この例は macOS（IOSurface）だけで動きます");
}

#[cfg(target_vendor = "apple")]
fn main() {
    use winit::event_loop::EventLoop;

    let event_loop = EventLoop::new().unwrap();
    event_loop.run_app(&mut app::App::default()).unwrap();
}

#[cfg(target_vendor = "apple")]
mod app {
    use std::ptr::NonNull;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use lonas::lonas::{
        Camera2D, Color, CullMode, DrawManager2D, DrawView, ExternalImage, GpuContext, Instance2D, MemoryUpdateType, Object2D, PaintType,
        PresentMode, ResourceManager, SurfaceDraw, SurfaceId, TextureId, Vector2f, Vertex, VertexLayout,
    };
    use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained, CFString};
    use objc2_io_surface::{IOSurfaceLockOptions, IOSurfaceRef, kIOSurfaceBytesPerElement, kIOSurfaceHeight, kIOSurfacePixelFormat, kIOSurfaceWidth};
    use winit::application::ApplicationHandler;
    use winit::event::WindowEvent;
    use winit::event_loop::ActiveEventLoop;
    use winit::window::{Window, WindowId};

    use super::common;

    const WIDTH: u32 = 3840;
    const HEIGHT: u32 = 2160;
    const FRAMES: u32 = 600;
    const MODES: [Mode; 3] = [Mode::External, Mode::Bgra, Mode::Rgba];

    #[derive(Copy, Clone, Debug)]
    enum Mode {
        External,
        Bgra,
        Rgba,
    }

    // test1.rs の SPRITE_WGSL と同じ形（色は掛けない）
    const SPRITE_WGSL: &str = r#"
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
fn vs_main(@location(0) position: vec3<f32>, @location(2) uv: vec2<f32>, @builtin(instance_index) index: u32) -> VertexOut {
    let inst = instances[instance_order[index]];
    return VertexOut(camera.view_projection * vec4(position.xy * inst.scale + inst.position, 0.0, 1.0), uv, inst.texture_slot);
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let t = texture_rects[in.texture_slot];
    return textureSample(atlas, atlas_sampler, t.rect.xy + in.uv * t.rect.zw, t.layer);
}
"#;

    #[derive(Default)]
    pub struct App {
        state: Option<State>,
    }

    struct State {
        window: Arc<Window>,
        gpu: GpuContext,
        surface: SurfaceId,
        resources: ResourceManager,
        manager: DrawManager2D,
        video: Object2D,
        texture: TextureId,
        frames: Vec<CFRetained<IOSurfaceRef>>,
        frame: u32,
        mode: usize,
        // そのモードで、中身を替える呼び出し（CPU で読む所を含む）と end_frame にかかった時間
        update_time: Duration,
        end_time: Duration,
        started: Instant,
        // プロセスの CPU の時間（ps で読む）。モードの始めの値
        cpu_started: f64,
    }

    impl State {
        fn new(window: Arc<Window>) -> Self {
            let size = window.inner_size();
            let mut config = common::config();
            // 4K の絵が 1 レイヤーに入る大きさ。動画は縮めて描くことが少ないため、ミップマップは作らない
            config.texture_atlas.size = 4096;
            config.texture_atlas.mip_level_count = 1;
            config.texture_atlas.padding = 1;
            // vsync で待つ時間を測らないように
            config.initial_present_mode = PresentMode::AutoNoVsync;
            let mut resource_config = common::resource_config();
            resource_config.texture_atlas = config.texture_atlas;
            let (mut gpu, surface) = GpuContext::new(window.clone(), size.width, size.height, config).unwrap();
            let mut resources = ResourceManager::new(resource_config);
            let shader = resources.register_shader(&format!("{}{}", lonas::wgsl::STRUCTS, SPRITE_WGSL)).unwrap();

            // 模様の違う 3 枚（動画のフレームの代わり）。中身はこの例の準備として CPU で書く
            let frames: Vec<_> = (0..3).map(create_surface).collect();
            let first = gpu.import_external_image(image(&frames[0])).expect("IOSurface を使えません");
            let texture = resources.register_external_texture(first).unwrap();

            let manager = DrawManager2D::new(&mut gpu, Camera2D { position: Vector2f::ZERO, rotation: 0.0, zoom: 1.0 }, VertexLayout::PositionColorUv);
            let mut video = Object2D::new(&gpu);
            video.memory_update_type(MemoryUpdateType::Static).paint_type(PaintType::Fill).shader(shader).cull_mode(CullMode::None).texture(texture);
            video.add_instance(Instance2D::default());

            println!("{WIDTH}×{HEIGHT} の BGRA を {FRAMES} フレームずつ差し替えて描きます");

            Self {
                window,
                gpu,
                surface,
                resources,
                manager,
                video,
                texture,
                frames,
                frame: 0,
                mode: 0,
                update_time: Duration::ZERO,
                end_time: Duration::ZERO,
                started: Instant::now(),
                cpu_started: cpu_seconds(),
            }
        }

        // 全部のモードを測り終えたら false
        fn redraw(&mut self) -> bool {
            let surface = &self.frames[(self.frame % 3) as usize];
            let update = Instant::now();

            match MODES[self.mode] {
                Mode::External => {
                    let frame = self.gpu.import_external_image(image(surface)).unwrap();
                    self.resources.update_external_texture(self.texture, frame).unwrap();
                }
                Mode::Bgra => {
                    let bytes = read_surface(surface, false);
                    self.resources.update_texture_bgra(self.texture, &bytes).unwrap();
                }
                Mode::Rgba => {
                    let bytes = read_surface(surface, true);
                    self.resources.update_texture_rgba(self.texture, &bytes).unwrap();
                }
            }

            self.update_time += update.elapsed();

            let size = self.window.inner_size();
            let (w, h) = (size.width as f32, size.height as f32);
            self.gpu.begin_frame();
            self.video.begin();
            for (x, y) in [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)] {
                self.video.vertex(Vertex::new_position_color_uv(x * w, y * h, 0.0, 1.0, 1.0, 1.0, 1.0, x, y));
            }
            self.video.end(&mut self.manager);

            let end = Instant::now();
            self.gpu
                .end_frame(&mut self.resources, &[SurfaceDraw {
                    surface: self.surface,
                    clear_color: Some(Color::BLACK),
                    views: &[DrawView::new(&self.manager)],
                    masks: &[],
                }], &mut [&mut self.manager])
                .expect("GPU のデバイスが失われました");
            self.end_time += end.elapsed();
            self.frame += 1;

            if self.frame == FRAMES {
                let per_frame = |time: Duration| time.as_secs_f64() * 1000.0 / FRAMES as f64;
                let wall = self.started.elapsed().as_secs_f64();
                let cpu = cpu_seconds() - self.cpu_started;
                println!(
                    "{:>8?}: 中身を替える {:5.2} ms、end_frame {:5.2} ms（表示を待つ時間を含む）、{:3.0} fps、プロセスの CPU {:3.0}%（1 フレーム {:5.2} ms）",
                    MODES[self.mode],
                    per_frame(self.update_time),
                    per_frame(self.end_time),
                    FRAMES as f64 / wall,
                    cpu / wall * 100.0,
                    cpu * 1000.0 / FRAMES as f64,
                );
                self.mode += 1;
                self.frame = 0;
                self.update_time = Duration::ZERO;
                self.end_time = Duration::ZERO;
                self.started = Instant::now();
                self.cpu_started = cpu_seconds();
            }

            self.mode < MODES.len()
        }
    }

    // このプロセスが使った CPU の時間（秒）。ps の TIME（分:秒.百分の一秒）を読む
    fn cpu_seconds() -> f64 {
        let output = std::process::Command::new("ps").args(["-o", "time=", "-p", &std::process::id().to_string()]).output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        let (minutes, seconds) = text.trim().split_once(':').unwrap();
        minutes.parse::<f64>().unwrap() * 60.0 + seconds.parse::<f64>().unwrap()
    }

    fn image(surface: &IOSurfaceRef) -> ExternalImage {
        ExternalImage::IoSurface(NonNull::from(surface).cast())
    }

    fn create_surface(index: u32) -> CFRetained<IOSurfaceRef> {
        // SAFETY: 定数の CFString を読むだけ
        let keys: [&CFString; 4] = unsafe { [kIOSurfaceWidth, kIOSurfaceHeight, kIOSurfaceBytesPerElement, kIOSurfacePixelFormat] };
        let values = [
            CFNumber::new_i32(WIDTH as i32),
            CFNumber::new_i32(HEIGHT as i32),
            CFNumber::new_i32(4),
            CFNumber::new_i32(u32::from_be_bytes(*b"BGRA") as i32),
        ];
        let values: Vec<&CFNumber> = values.iter().map(|value| &**value).collect();
        let properties = CFDictionary::from_slices(&keys, &values);
        // SAFETY: 正しい型の値だけを持つ辞書
        let surface = unsafe { IOSurfaceRef::new(properties.as_opaque()) }.expect("IOSurface を作れません");

        // 斜めの縞。フレームごとにずらす
        // SAFETY: lock の間だけ、行の長さを守って書く
        unsafe {
            surface.lock(IOSurfaceLockOptions::empty(), std::ptr::null_mut());
            let base = surface.base_address().as_ptr().cast::<u8>();
            let row = surface.bytes_per_row();
            for y in 0..HEIGHT as usize {
                let line = std::slice::from_raw_parts_mut(base.add(y * row), WIDTH as usize * 4);
                for (x, texel) in line.chunks_mut(4).enumerate() {
                    let stripe = ((x + y + index as usize * 80) / 120) % 3;
                    let [b, g, r] = [[255, 120, 40], [60, 200, 90], [40, 70, 230]][stripe];
                    texel.copy_from_slice(&[b, g, r, 255]);
                }
            }
            surface.unlock(IOSurfaceLockOptions::empty(), std::ptr::null_mut());
        }

        surface
    }

    // CPU の道：IOSurface を読んで詰める（今の Aevon が CVPixelBuffer を読むのと同じ）。swap なら RGBA に並べ替える
    fn read_surface(surface: &IOSurfaceRef, swap: bool) -> Vec<u8> {
        let mut bytes = Vec::with_capacity((WIDTH * HEIGHT * 4) as usize);
        // SAFETY: lock の間だけ読む
        unsafe {
            surface.lock(IOSurfaceLockOptions::ReadOnly, std::ptr::null_mut());
            let base = surface.base_address().as_ptr().cast::<u8>();
            let row = surface.bytes_per_row();
            for y in 0..HEIGHT as usize {
                let line = std::slice::from_raw_parts(base.add(y * row), WIDTH as usize * 4);
                if swap {
                    bytes.extend(line.chunks(4).flat_map(|p| [p[2], p[1], p[0], p[3]]));
                } else {
                    bytes.extend_from_slice(line);
                }
            }
            surface.unlock(IOSurfaceLockOptions::ReadOnly, std::ptr::null_mut());
        }
        bytes
    }

    impl ApplicationHandler for App {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            if self.state.is_none() {
                let attributes = Window::default_attributes().with_title("Lonas: external texture");
                self.state = Some(State::new(Arc::new(event_loop.create_window(attributes).unwrap())));
            }
        }

        fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
            let Some(state) = &mut self.state else { return };

            match event {
                WindowEvent::CloseRequested => event_loop.exit(),
                WindowEvent::Resized(size) => state.gpu.resize(state.surface, size.width, size.height),
                WindowEvent::RedrawRequested => {
                    if state.redraw() {
                        state.window.request_redraw();
                    } else {
                        event_loop.exit();
                    }
                }
                _ => {}
            }
        }
    }
}
