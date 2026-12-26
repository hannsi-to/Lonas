// GpuContext：device / queue / サーフェス・ヒープ・フレーム境界（§6・§8・§9）
// パイプライン・Compute のパスは段階 6 以降で足す

pub(crate) mod color_target;
mod external;
mod features;
pub(crate) mod frame;
pub(crate) mod heap;
pub(crate) mod mask;
mod surface;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use raw_window_handle::{HasDisplayHandle, HasWindowHandle};

use crate::config::{AlphaMode, AntiAliasing, Backend, LonasConfig, PowerPreference, PresentMode};
use crate::error::LonasError;
use crate::math::Vector2f;
use crate::resource::ResourceManager;
use crate::draw::{Dimension, DrawManagerCore, DrawView};
use crate::render::{self, Renderer, TargetFormat};
use crate::slots::Slots;
use crate::{color::Color, memory::ManagerId};
use frame::FrameClock;
use heap::Heap;
pub use color_target::{ColorTargetDraw, ColorTargetId, MAX_COLOR_TARGET_SIZE};
use color_target::ColorTargetEntry;
pub use external::{ExternalFrame, ExternalImage};
pub use mask::{MaskDraw, MaskTargetId};
use mask::MaskEntry;
pub use surface::SurfaceId;
use surface::SurfaceState;

// end_frame に 2D / 3D の DrawManager* を混ぜて渡すためのトレイト（§9）。DrawManager2D / DrawManager3D が実装する
pub trait DrawManager: sealed::Sealed {}

pub(crate) mod sealed {
    pub trait Sealed {
        fn core(&mut self) -> &mut crate::draw::DrawManagerCore;
        fn core_ref(&self) -> &crate::draw::DrawManagerCore;
        // 描くサーフェスの大きさから求めた、カメラの番号ごとの値。view で差し替えたカメラと切り取りを使う
        // 投影は viewport_size（サーフェスの大きさ）で作り、シェーダーに渡す Camera::viewport_size は pixel_size（描く絵の画素の数）にする
        // 2 つが違うのは、描く解像度の倍率が 1 でないサーフェス（§11 描く解像度）
        // jitter は TAA のカメラのずらし（描く絵のピクセル）。TAA 以外は 0
        fn camera_frames(
            &self,
            viewport_size: crate::math::Vector2f,
            pixel_size: crate::math::Vector2f,
            jitter: crate::math::Vector2f,
            view: &crate::draw::DrawView,
        ) -> Vec<Option<crate::draw::CameraFrame>>;
        fn camera_slot(&self, id: crate::draw::CameraId) -> u32;
    }
}

// サーフェスごとの描画（§9・§11 複数ウィンドウ）
pub struct SurfaceDraw<'a> {
    pub surface: SurfaceId,
    // None ならクリアしない（§10 深度バッファとクリア）
    pub clear_color: Option<Color>,
    // 渡した順に描画する。DrawManager* の実体は end_frame の draw_managers に渡す（§11 同じ DrawManager* を複数のサーフェスに描く）
    pub views: &'a [DrawView],
    // このサーフェスのマスクに描くもの（§10 切り取り）。views より先に、マスクを消してから描く。渡さなかったマスクは消すだけ
    pub masks: &'a [MaskDraw<'a>],
}

// 描き先。DrawManager* の描画のバッファは、DrawManager* × 描き先ごとに持つ
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum DrawTarget {
    Surface(SurfaceId),
    Color(ColorTargetId),
}

// SurfaceId の発行元を区別するための番号（ResourceManager と同じ考え方、§11 ID）
static NEXT_GPU_CONTEXT_ID: AtomicU32 = AtomicU32::new(0);

pub struct GpuContext {
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: LonasConfig,
    surfaces: Slots<SurfaceState>,
    // マスク（§10 切り取り）
    masks: Slots<MaskEntry>,
    // 画面の外の色の絵（§10 色の絵）
    color_targets: Slots<ColorTargetEntry>,
    heap: Heap,
    renderer: Renderer,
    frame: FrameClock,
    next_manager_id: u32,
    // デバイスが失われた理由。wgpu のコールバックが別のスレッドから書き込むことがある（§12 デバイスの喪失）
    device_lost: Arc<Mutex<Option<String>>>,
    // ウィンドウなしの GpuContext が生きている間持つ。device より後に drop するため最後に置く
    #[cfg(test)]
    _gpu_test_lock: Option<GpuTestLock>,
}

// GPU を使うテストを 1 つずつ動かすためのロック。並列にデバイスを作ると止まる環境があるため
// GpuContext を Send に保つため、MutexGuard ではなく Condvar で待つ
#[cfg(test)]
struct GpuTestLock;

#[cfg(test)]
static GPU_TEST_LOCKED: (std::sync::Mutex<bool>, std::sync::Condvar) = (std::sync::Mutex::new(false), std::sync::Condvar::new());

#[cfg(test)]
impl GpuTestLock {
    fn acquire() -> Self {
        let (locked, released) = &GPU_TEST_LOCKED;
        let mut locked = locked.lock().unwrap_or_else(std::sync::PoisonError::into_inner);

        while *locked {
            locked = released.wait(locked).unwrap_or_else(std::sync::PoisonError::into_inner);
        }

        *locked = true;
        GpuTestLock
    }
}

#[cfg(test)]
impl Drop for GpuTestLock {
    fn drop(&mut self) {
        let (locked, released) = &GPU_TEST_LOCKED;

        *locked.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = false;
        released.notify_one();
    }
}

impl GpuContext {
    // 最初のサーフェスと設定を受け取り、そのサーフェスの SurfaceId も返す（§9・§11 複数ウィンドウ）
    // 環境に起因するエラーは Result、config の値が不正なら panic（§3）
    // window は GpuContext が持ち続けるため、所有権ごと渡す（winit なら Arc<Window>）
    pub fn new(
        window: impl HasWindowHandle + HasDisplayHandle + Send + Sync + 'static,
        width: u32,
        height: u32,
        config: LonasConfig,
    ) -> Result<(Self, SurfaceId), LonasError> {
        config.validate();

        let instance = create_instance(config.backend, config.alpha_mode);
        let surface = instance.create_surface(window).map_err(LonasError::CreateSurface)?;
        let mut context = pollster::block_on(Self::with_instance(instance, Some(&surface), config))?;
        let id = context.push_surface(surface, width, height)?;

        Ok((context, id))
    }

    pub fn add_surface(
        &mut self,
        window: impl HasWindowHandle + HasDisplayHandle + Send + Sync + 'static,
        width: u32,
        height: u32,
    ) -> Result<SurfaceId, LonasError> {
        let surface = self.instance.create_surface(window).map_err(LonasError::CreateSurface)?;

        self.push_surface(surface, width, height)
    }

    // サーフェスを持たない GpuContext。GPU を使うテストで使う（PLAN.md 全体の方針）
    #[cfg(test)]
    // 作ってから drop するまで、他の GPU を使うテストを待たせる
    // 環境変数 LONAS_SKIP_GPU_TESTS があれば GPU を使わずに Err を返し、GPU を使うテストを飛ばさせる（CI 用）
    pub(crate) fn new_headless(config: LonasConfig) -> Result<Self, LonasError> {
        config.validate();

        if std::env::var_os("LONAS_SKIP_GPU_TESTS").is_some() {
            // テストだけで使うため、専用の種類は作らずに UnsupportedAdapter を借りる
            return Err(LonasError::UnsupportedAdapter { missing: "調べていません（LONAS_SKIP_GPU_TESTS が設定されています）" });
        }

        let lock = GpuTestLock::acquire();
        let mut context = pollster::block_on(Self::with_instance(create_instance(config.backend, config.alpha_mode), None, config))?;
        context._gpu_test_lock = Some(lock);

        Ok(context)
    }

    async fn with_instance(
        instance: wgpu::Instance,
        compatible_surface: Option<&wgpu::Surface<'_>>,
        config: LonasConfig,
    ) -> Result<Self, LonasError> {
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: to_wgpu_power_preference(config.power_preference),
                compatible_surface,
                ..Default::default()
            })
            .await
            .map_err(LonasError::AdapterNotFound)?;

        if let Some(missing) = features::find_missing(adapter.features(), adapter.get_downlevel_capabilities().flags) {
            return Err(LonasError::UnsupportedAdapter { missing });
        }

        check_limits(&config, &adapter.limits())?;

        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("Lonas"),
                required_features: features::requested(adapter.features()),
                // アトラスの大きさなどをアダプターの上限まで使えるようにする
                required_limits: adapter.limits(),
                // wgpu の既定（128〜256 MB）より小さい区画にして、余りを減らす。CPU から書く区画はこの半分になる
                memory_hints: wgpu::MemoryHints::Manual { suballocated_device_memory_block_size: memory_block_size(adapter.get_info().backend) },
                ..Default::default()
            })
            .await
            .map_err(LonasError::RequestDevice)?;

        let device_lost = Arc::new(Mutex::new(None));
        let record = device_lost.clone();
        device.set_device_lost_callback(move |reason, message| record_device_lost(&record, reason, message));

        let heap = Heap::new(&config);
        let renderer = Renderer::new(&device, &queue, &config);

        let id = NEXT_GPU_CONTEXT_ID.fetch_add(1, Ordering::Relaxed);

        Ok(Self {
            instance,
            adapter,
            device,
            queue,
            config,
            surfaces: Slots::new(id, 0),
            masks: Slots::new(id, 0),
            color_targets: Slots::new(id, 0),
            heap,
            renderer,
            frame: FrameClock::new(),
            next_manager_id: 0,
            device_lost,
            #[cfg(test)]
            _gpu_test_lock: None,
        })
    }

    fn push_surface(&mut self, surface: wgpu::Surface<'static>, width: u32, height: u32) -> Result<SurfaceId, LonasError> {
        let anti_aliasing = self.config.initial_anti_aliasing;

        self.check_anti_aliasing(anti_aliasing)?;

        let state =
            SurfaceState::new(surface, &self.adapter, width, height, self.config.initial_present_mode, self.config.alpha_mode, anti_aliasing)?;

        Ok(SurfaceId(self.surfaces.insert(state)))
    }

    // サーフェスを取り除き、new / add_surface で渡したウィンドウを手放す（§11 複数ウィンドウ）
    // 以降、その SurfaceId を渡すと panic。番号は再利用されるが、世代で古い ID と区別する
    // そのサーフェスのマスクも消える（以降、そのマスクの MaskTargetId を渡すと panic）
    pub fn remove_surface(&mut self, surface: SurfaceId) {
        self.check_surface(surface);

        if let Some(state) = self.surfaces.remove(surface.0) {
            for mask in state.masks.ids() {
                self.masks.remove(mask.0);
            }
        }
    }

    // サーフェスと同じ大きさのマスクを作る（§10 切り取り）。大きさはサーフェスの描く絵（§11 描く解像度）についていく
    // 描くものは end_frame の SurfaceDraw::masks で渡し、Object2D::mask で使う。画像は 1 画素 4 バイトで、アルファを濃さとして使う
    pub fn create_mask_target(&mut self, surface: SurfaceId) -> MaskTargetId {
        self.check_surface(surface);

        let id = MaskTargetId(self.masks.insert(MaskEntry { surface }));
        self.surface_mut(surface).masks.add(id);
        id
    }

    // 以降、その MaskTargetId を end_frame に渡すと panic。Object2D::mask で使っている物はマスクなしで描く（警告する）
    pub fn remove_mask_target(&mut self, mask: MaskTargetId) {
        assert!(self.masks.owns(mask.0), "別の GpuContext の MaskTargetId です");
        let entry = self.masks.remove(mask.0).expect("削除済みの MaskTargetId です");

        self.surface_mut(entry.surface).masks.remove(mask);
    }

    pub fn is_mask_target_valid(&self, mask: MaskTargetId) -> bool {
        self.masks.owns(mask.0) && self.masks.get(mask.0).is_some()
    }

    // 画面の外の色の絵を作る（§10 色の絵）。中身は透明な黒で始まり、描かないフレームは前の中身を残す
    // 描くものは end_frame_with_color_targets の ColorTargetDraw で渡し、Object2D::target で描き先に選び、Object2D::bind_texture で読む
    // 幅・高さが 0、または MAX_COLOR_TARGET_SIZE（4096）かアダプターの上限を超えると panic
    pub fn create_color_target(&mut self, width: u32, height: u32) -> ColorTargetId {
        let max = MAX_COLOR_TARGET_SIZE.min(self.device.limits().max_texture_dimension_2d);

        assert!(
            (1..=max).contains(&width) && (1..=max).contains(&height),
            "create_color_target の大きさは 1〜{max} にしてください（{width} × {height}）",
        );

        ColorTargetId(self.color_targets.insert(ColorTargetEntry::new(&self.device, width, height, 1)))
    }

    // create_color_target と同じ。MSAA の数を指定して作る（§10 色の絵のアンチエイリアス）。1 ならアンチエイリアスなし
    // 描く所は MSAA の絵で、その色の絵を描き終えた時（と、写しの直前）に読む所の絵へまとめる。読む・写す（backdrop）・bind_texture は、まとめた方を使う
    // 使えない数は UnsupportedSampleCount（サーフェスの set_anti_aliasing と同じ）
    pub fn create_color_target_with_samples(&mut self, width: u32, height: u32, samples: u32) -> Result<ColorTargetId, LonasError> {
        self.check_color_target_samples(samples)?;
        let id = self.create_color_target(width, height);
        self.color_targets.get_mut(id.0).expect("いま作った").set_samples(&self.device, samples);

        Ok(id)
    }

    // MSAA の数を替える。同じ数なら何もしない。替えると MSAA の絵を作り直すので、描く所の前の中身は残らない
    // （clear_color が None でも、次に描く時は透明な黒から。読む所の絵は、次に描くまで前の中身のまま）
    // 別の GpuContext の・削除済みの ID は panic。使えない数は UnsupportedSampleCount で、数は替えない
    pub fn set_color_target_samples(&mut self, target: ColorTargetId, samples: u32) -> Result<(), LonasError> {
        assert!(self.color_targets.owns(target.0), "別の GpuContext の ColorTargetId です");
        assert!(self.color_targets.get(target.0).is_some(), "削除済みの ColorTargetId です");
        self.check_color_target_samples(samples)?;
        self.color_targets.get_mut(target.0).expect("上で確かめた").set_samples(&self.device, samples);

        Ok(())
    }

    // MSAA の数（1 ならアンチエイリアスなし）。別の GpuContext の・削除済みの ID は panic
    pub fn color_target_samples(&self, target: ColorTargetId) -> u32 {
        assert!(self.color_targets.owns(target.0), "別の GpuContext の ColorTargetId です");
        self.color_targets.get(target.0).expect("削除済みの ColorTargetId です").samples
    }

    // target の中身を、with と同じテクスチャに置く（メモリを使い回す。§10 色の絵の使い回し）。大きさが違えば panic
    // 描くと、同じテクスチャを使うほかの色の絵の中身も消える。後で要る中身を消さないように並べるのは、呼ぶ側
    // target の前の中身は残らない。with を消しても、target はそのテクスチャを使い続ける
    pub fn share_color_target(&mut self, target: ColorTargetId, with: ColorTargetId) {
        assert_eq!(self.color_target_size(target), self.color_target_size(with), "share_color_target の色の絵は、大きさが同じでなければなりません");

        let entry = self.color_targets.get(with.0).expect("上で確かめた");
        let picture = (entry.texture.clone(), entry.view.clone());
        self.color_targets.get_mut(target.0).expect("上で確かめた").share(picture);
    }

    // share_color_target をやめて、自分だけのテクスチャを持つ（中身は透明な黒から）
    pub fn unshare_color_target(&mut self, target: ColorTargetId) {
        assert!(self.color_targets.owns(target.0), "別の GpuContext の ColorTargetId です");
        self.color_targets.get_mut(target.0).expect("削除済みの ColorTargetId です").unshare(&self.device);
    }

    // 2 つの色の絵が、同じテクスチャを使っているか
    pub fn color_targets_share(&self, one: ColorTargetId, other: ColorTargetId) -> bool {
        let texture = |id: ColorTargetId| self.color_targets.get(id.0).map(|entry| &entry.texture);

        self.color_targets.owns(one.0) && self.color_targets.owns(other.0) && texture(one).is_some() && texture(one) == texture(other)
    }

    // 以降、その ColorTargetId を end_frame_with_color_targets に渡すと panic。bind_texture で読んでいる物は透明な黒を読む（警告する）
    // target() で選んでいる物は描かない
    pub fn remove_color_target(&mut self, target: ColorTargetId) {
        assert!(self.color_targets.owns(target.0), "別の GpuContext の ColorTargetId です");
        self.color_targets.remove(target.0).expect("削除済みの ColorTargetId です");
    }

    pub fn is_color_target_valid(&self, target: ColorTargetId) -> bool {
        self.color_targets.owns(target.0) && self.color_targets.get(target.0).is_some()
    }

    // 作った時の大きさ（画素）。別の GpuContext の・削除済みの ID は panic
    pub fn color_target_size(&self, target: ColorTargetId) -> (u32, u32) {
        assert!(self.color_targets.owns(target.0), "別の GpuContext の ColorTargetId です");
        self.color_targets.get(target.0).expect("削除済みの ColorTargetId です").size
    }

    // テストで、色の絵を読み戻す
    #[cfg(test)]
    pub(crate) fn read_color_target(&self, target: ColorTargetId) -> Vec<[u8; 4]> {
        let entry = self.color_targets.get(target.0).expect("削除済みの ColorTargetId です");

        color_target::read_texture(&self.device, &self.queue, &entry.texture)
    }

    // 大きさを記録するだけにし、次の begin_frame で反映する（§11 深度バッファのリサイズ時）
    pub fn resize(&mut self, surface: SurfaceId, width: u32, height: u32) {
        self.surface_mut(surface).resize(width, height);
    }

    // resize で通知された大きさ（ピクセル）
    pub fn surface_size(&self, surface: SurfaceId) -> Vector2f {
        let (width, height) = self.surface(surface).size();

        Vector2f::new(width as f32, height as f32)
    }

    // 反映は次の begin_frame（§8）
    pub fn set_present_mode(&mut self, surface: SurfaceId, mode: PresentMode) -> Result<(), LonasError> {
        self.surface_mut(surface).set_present_mode(mode)
    }

    // 反映は次の begin_frame（§11 実行中の切り替え）。描画先の作り直しは段階 8 で行う
    pub fn set_anti_aliasing(&mut self, surface: SurfaceId, anti_aliasing: AntiAliasing) -> Result<(), LonasError> {
        self.check_anti_aliasing(anti_aliasing)?;
        self.surface_mut(surface).set_anti_aliasing(anti_aliasing);

        Ok(())
    }

    // 描く解像度の倍率（§11 描く解像度）。反映は次の begin_frame
    // 1 でなければ、縦横に倍率を掛けた大きさ（四捨五入）の絵に描き、出す時にサーフェスいっぱいに線形で引き伸ばす
    // 座標・カメラ・2D の原点・surface_size は倍率 1 の時と同じ。マスク・深度・アンチエイリアスの絵は描く絵の大きさで作る
    // シェーダーの Camera::viewport_size は描く絵の大きさ（画素）になる。1 にすると、今までどおりサーフェスに直に描く（余計な絵を作らない）
    // scale は 0 より大きく 1 以下。それ以外（NaN を含む）は誤用として panic
    pub fn set_render_scale(&mut self, surface: SurfaceId, scale: f32) {
        assert!(scale > 0.0 && scale <= 1.0, "set_render_scale の倍率は 0 より大きく 1 以下にしてください（{scale}）");
        self.surface_mut(surface).set_render_scale(scale);
    }

    // 反映済みの描く解像度の倍率（§11 描く解像度）。set_render_scale の値は、次の begin_frame の後に返る
    pub fn render_scale(&self, surface: SurfaceId) -> f32 {
        self.surface(surface).render_scale()
    }

    // ブロック圧縮の絵（ResourceManager::register_texture_compressed）を置けるか（§11 圧縮したままのテクスチャ）
    pub fn supports_compressed_textures(&self) -> bool {
        self.device.features().contains(wgpu::Features::TEXTURE_COMPRESSION_BC)
    }

    // MSAA の絵（マスクの物も）を、描画のパスの間だけ持つか（§11 MSAA の絵をパスの間だけ持つ）。最初は false
    // true なら、対応する GPU（Apple シリコンなど）では MSAA の絵がメモリを使わない。描かれる物は変わらない。次の end_frame から効く
    // clear_color が None のフレームと、3D を含む DrawView が 2 つ以上のフレームでは、今まで通りメモリに持つ
    // true の間に消したフレームの MSAA の絵は残らないため、その後に clear_color を None にしても、前に描いた物には重ならない
    // 別の GpuContext の・削除済みの SurfaceId は panic
    pub fn set_transient_msaa(&mut self, surface: SurfaceId, transient: bool) {
        self.surface_mut(surface).transient_msaa = transient;
    }

    // テストで、サーフェスの MSAA の絵の使い方
    #[cfg(test)]
    pub(crate) fn msaa_usages(&self, surface: SurfaceId) -> Option<wgpu::TextureUsages> {
        self.surface(surface).msaa_usages()
    }

    // サーフェスに描くための絵を手放す（§11 描かないサーフェスの絵を手放す）
    // 手放すのは、MSAA の絵・深度・後処理の中間の絵・TAA の履歴と動きのベクトル・描く解像度の小さい絵・マスクの絵
    // 止めた層など、しばらく描かないサーフェスで呼ぶ。次にそのサーフェスを end_frame に渡した時に、要る分だけ作り直す
    // いつ呼んでもよい（begin_frame の前でも後でも、何度でも。持っていなければ何もしない）。設定（アンチエイリアス・倍率・マスク）は変わらない
    // 作り直した絵に前の中身はない（大きさを変えた時と同じ）：TAA は履歴なしから始まり、アンチエイリアスを使っていて
    // clear_color が None のサーフェスは、前のフレームまでに描いた物が残らない。毎フレーム消すサーフェスでは、描かれる物は変わらない
    // 別の GpuContext の・削除済みの SurfaceId は panic
    pub fn release_surface_targets(&mut self, surface: SurfaceId) {
        self.surface_mut(surface).release_targets();
    }

    // 溜まっているシェーダー・テクスチャの登録・更新・解除を、end_frame を待たずに今 GPU へ送る（§11 GPU との分担）
    // ResourceManager が持っている画像のバイト列は、送った後すぐ捨てる。大きい絵をたくさん続けて登録する時に、
    // 1 枚ごとに呼ぶと、CPU 側に溜まるのは 1 枚分で済む（呼ばなければ、次の end_frame まで全部持つ）
    // いつ呼んでもよい（begin_frame の前でも後でも、何度でも。溜まっていなければ何もしない）。描かれる物は変わらない
    // グリフは送らない（フレームの区切りで置く）。1 回呼ぶごとに 1 回 submit する
    pub fn flush_resources(&mut self, resource_manager: &mut ResourceManager) {
        if !resource_manager.has_changes() {
            return;
        }

        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("Lonas flush resources") });

        self.renderer.apply_shader_and_texture_changes(&self.device, &self.queue, &mut encoder, resource_manager);
        self.queue.submit([encoder.finish()]);
    }

    // カメラのカット。そのサーフェスの TAA の履歴を無効化する（§11）
    pub fn invalidate_history(&mut self, surface: SurfaceId) {
        self.surface_mut(surface).history_invalidated = true;
    }

    // フレームの開始。フレーム番号を進め、溜まったサーフェスの変更を反映する。描画先の取得は行わない（§9）
    pub fn begin_frame(&mut self) {
        self.frame.begin();

        for surface in self.surfaces.iter_mut() {
            surface.apply_pending(&self.device);
        }
    }

    // §9 の end_frame の処理の順に行う
    // デバイスが失われていたら GPU の処理をせずに Err(DeviceLost) を返す。以降のフレームも毎回返す（§12 デバイスの喪失）
    // draw_managers には、そのフレームで使う DrawManager* を 1 回ずつ渡す。surfaces の DrawView がそれを指す
    // （§11 同じ DrawManager* を複数のサーフェスに描く）。ヒープの処理と uniform の転送は DrawManager* ごとに 1 回、
    // カメラ・Compute・描画は DrawView ごとに行う
    pub fn end_frame(
        &mut self,
        resource_manager: &mut ResourceManager,
        surfaces: &[SurfaceDraw<'_>],
        draw_managers: &mut [&mut dyn DrawManager],
    ) -> Result<(), LonasError> {
        self.end_frame_with_color_targets(resource_manager, &[], surfaces, draw_managers)
    }

    // end_frame と同じ。サーフェスより先に、color_targets を渡した順に画面の外の色の絵へ描く（§10 色の絵）
    // 先に描いた色の絵は、後の色の絵・サーフェスで bind_texture から読める（同じフレームの中）
    pub fn end_frame_with_color_targets(
        &mut self,
        resource_manager: &mut ResourceManager,
        color_targets: &[ColorTargetDraw<'_>],
        surfaces: &[SurfaceDraw<'_>],
        draw_managers: &mut [&mut dyn DrawManager],
    ) -> Result<(), LonasError> {
        let state = self.frame.state();

        if !state.in_frame {
            panic!("begin_frame の前に end_frame が呼ばれました");
        }

        // register_shader の約束事の検査は ResourceConfig::bindings で行うため、同じ値でなければ誤用（§11 ResourceManager）
        assert_eq!(
            resource_manager.bindings(),
            &self.config.bindings,
            "ResourceConfig::bindings が LonasConfig::bindings と違います。同じ値を渡してください",
        );
        // テクスチャの場所は ResourceConfig::texture_atlas で決めるため、同じ値でなければ誤用（§11 容量を超えた場合）
        assert_eq!(
            resource_manager.texture_atlas_config(),
            &self.config.texture_atlas,
            "ResourceConfig::texture_atlas が LonasConfig::texture_atlas と違います。同じ値を渡してください",
        );

        let mut seen = HashSet::new();

        // 別の GpuContext の、または削除済みの SurfaceId は、GPU の処理を始める前に panic する（§9 誤用時は panic）
        for draw in surfaces.iter() {
            self.check_surface(draw.surface);
            assert!(
                seen.insert(draw.surface),
                "同じサーフェスが end_frame に 2 回以上渡されました。1 つの SurfaceDraw の views に並べてください",
            );
        }

        // DrawManager* は 1 回ずつ。DrawView が指す DrawManager* は draw_managers にあること（§9 誤用時は panic）
        let mut index_of: HashMap<ManagerId, usize> = HashMap::new();

        for (index, manager) in draw_managers.iter().enumerate() {
            assert!(index_of.insert(manager.core_ref().id, index).is_none(), "同じ DrawManager が end_frame の draw_managers に 2 回以上渡されました");
        }

        for draw in surfaces {
            let mut in_surface = HashSet::new();
            let mut targets = HashSet::new();

            for mask in draw.masks {
                assert!(self.masks.owns(mask.target.0), "別の GpuContext の MaskTargetId です");
                let entry = self.masks.get(mask.target.0).expect("削除済みの MaskTargetId が end_frame に渡されました");
                assert_eq!(entry.surface, draw.surface, "SurfaceDraw::masks に、別のサーフェスのマスクが渡されました");
                assert!(targets.insert(mask.target), "1 つのサーフェスの masks に、同じマスクが 2 回以上あります");
            }

            for view in draw.views.iter().chain(draw.masks.iter().flat_map(|mask| mask.views)) {
                assert!(index_of.contains_key(&view.manager), "DrawView が指す DrawManager が end_frame の draw_managers に渡されていません");
                assert!(
                    in_surface.insert(view.manager),
                    "1 つのサーフェスの views と masks に、同じ DrawManager の DrawView が 2 つ以上あります",
                );
            }
        }

        // 色の絵（§10 色の絵）：別の GpuContext の・消した色の絵、同じ色の絵を 2 回、1 つの色の絵の views に同じ DrawManager* を 2 回は panic
        let mut seen_colors = HashSet::new();

        for draw in color_targets {
            assert!(self.color_targets.owns(draw.target.0), "別の GpuContext の ColorTargetId です");
            assert!(self.color_targets.get(draw.target.0).is_some(), "削除済みの ColorTargetId が end_frame_with_color_targets に渡されました");
            assert!(seen_colors.insert(draw.target), "同じ色の絵が end_frame_with_color_targets に 2 回以上渡されました");

            let mut in_target = HashSet::new();

            for view in draw.views {
                assert!(index_of.contains_key(&view.manager), "DrawView が指す DrawManager が end_frame の draw_managers に渡されていません");
                assert!(in_target.insert(view.manager), "1 つの色の絵の views に、同じ DrawManager の DrawView が 2 つ以上あります");

                // backdrop を使う物があれば、写しを用意する（§10 ここまで描いた物の写し）
                let uses_backdrop = draw_managers[index_of[&view.manager]]
                    .core_ref()
                    .draw_commands
                    .iter()
                    .any(|command| command.effect.target == Some(draw.target) && command.effect.backdrop.is_some());

                if uses_backdrop {
                    self.color_targets.get_mut(draw.target.0).expect("上で確かめた").ensure_backdrop(&self.device);
                }
            }
        }

        if let Err(error) = self.check_device() {
            self.abandon_frame(draw_managers);
            return Err(error);
        }

        let frame = state.number;
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("Lonas frame") });

        {
            let mut managers: Vec<&mut DrawManagerCore> = draw_managers.iter_mut().map(|manager| manager.core()).collect();

            // 1. 前のフレームの後片付け：map し直しが終わった staging バッファを空きに戻す
            // wgpu 30 の poll の失敗（Timeout / WrongSubmissionIndex）は待つ場合のもので、Poll では起きないはず。起きたら知らせる
            // デバイスの喪失は poll ではなく、set_device_lost_callback で知る（§12 デバイスの喪失）
            if let Err(error) = self.device.poll(wgpu::PollType::Poll) {
                log::warn!("device.poll が失敗しました: {error}");
            }

            for manager in managers.iter_mut() {
                manager.staging.reclaim();
            }

            // 2. リソースの反映。テクスチャのミップマップなどの命令は、このフレームの encoder に入る
            self.renderer.apply_resource_changes(&self.device, &self.queue, &mut encoder, resource_manager);
            // このフレームの write_text は終わっている（グリフのアトラスへの配置は apply_resource_changes で済んでいる）
            // ベクターのキャッシュの追い出しとフレームの区切り（§13）
            #[cfg(feature = "text")]
            resource_manager.finish_text_frame();

            // 3. ヒープの処理。TAA を使うサーフェスがあれば、インスタンスの前のフレームの値を残す
            let keep_previous = surfaces_use_taa(&self.surfaces, &seen);
            self.heap.process(&self.device, &mut encoder, &mut managers, frame, keep_previous);

            // 4. uniform：DrawManager* ごとに 1 回（何枚のサーフェスに描いても同じ値）
            for manager in managers.iter() {
                self.renderer.write_uniforms(&self.device, &mut encoder, manager);
            }
        }

        // 5. カメラと Compute：DrawView ごとに描画の順を決め、引数とインスタンス番号のリストを書かせる
        // マスクに描く DrawView（§10 切り取り）も同じく用意する
        let motion_format = self.config.taa.motion_vector_format;
        let mut prepared = Vec::new();
        let mut prepared_masks = Vec::new();
        let effects = render::EffectContext { color_targets: &self.color_targets };

        // 色の絵：大きさは色の絵のもの。アンチエイリアス・ずらし・マスクはない
        let prepared_colors: Vec<Vec<_>> = color_targets
            .iter()
            .map(|draw| {
                let entry = self.color_targets.get(draw.target.0).expect("end_frame の最初に確かめた");
                let (width, height) = entry.size;
                let viewport = Vector2f::new(width as f32, height as f32);
                let target = TargetFormat { color: color_target::COLOR_TARGET_FORMAT, sample_count: entry.samples, motion: None, mask: false };

                draw.views
                    .iter()
                    .map(|view| {
                        let manager = &mut draw_managers[index_of[&view.manager]];
                        let cameras = manager.camera_frames(viewport, viewport, Vector2f::ZERO, view);
                        let camera_slots: Vec<u32> =
                            manager.core_ref().draw_commands.iter().map(|command| manager.camera_slot(command.settings.camera)).collect();

                        self.renderer.prepare(
                            &self.device,
                            &self.queue,
                            &mut encoder,
                            &self.heap,
                            resource_manager,
                            manager.core(),
                            DrawTarget::Color(draw.target),
                            &cameras,
                            &camera_slots,
                            target,
                            (width, height),
                            render::ClipContext { masks: render::clip::MaskSource::ColorTarget, masks_view: None },
                            &effects,
                            frame,
                        )
                    })
                    .collect()
            })
            .collect();

        for draw in surfaces {
            let surface = self.surfaces.get_mut(draw.surface.0).expect("end_frame の最初に確かめた");
            let (width, height) = surface.size();
            // 投影はサーフェスの大きさで作り、描く絵は倍率を掛けた大きさにする（§11 描く解像度）
            let viewport = Vector2f::new(width.max(1) as f32, height.max(1) as f32);
            let (render_width, render_height) = surface.render_size();
            let target_size = (render_width.max(1), render_height.max(1));
            let pixel_size = Vector2f::new(target_size.0 as f32, target_size.1 as f32);
            let anti_aliasing = surface.anti_aliasing;
            let sample_count = render::antialiasing::sample_count(anti_aliasing);
            let target = TargetFormat {
                color: surface.format(),
                sample_count,
                motion: (anti_aliasing == AntiAliasing::Taa).then(|| render::antialiasing::motion_texture_format(motion_format)),
                mask: false,
            };
            let mask_target = TargetFormat { color: mask::MASK_FORMAT, sample_count, motion: None, mask: true };
            // TAA はフレームごとにカメラを 1 ピクセル未満ずらす（§11 TAA で必要になるもの）
            let jitter = if anti_aliasing == AntiAliasing::Taa { render::antialiasing::jitter(frame) } else { Vector2f::ZERO };

            surface.masks.prepare(&self.device, target_size, sample_count, surface.transient_msaa);

            let surface = self.surfaces.get(draw.surface.0).expect("end_frame の最初に確かめた");
            let mask_layers = surface.masks.layers();
            let masks_view = surface.masks.textures().map(|textures| &textures.array_view);
            let mut prepare_view = |view: &DrawView, target: TargetFormat, jitter: Vector2f, clip: render::ClipContext<'_>| {
                let manager = &mut draw_managers[index_of[&view.manager]];
                let cameras = manager.camera_frames(viewport, pixel_size, jitter, view);
                let commands = &manager.core().draw_commands;
                let camera_ids: Vec<_> = commands.iter().map(|command| command.settings.camera).collect();
                let camera_slots: Vec<u32> = camera_ids.into_iter().map(|id| manager.camera_slot(id)).collect();
                let core = manager.core();

                self.renderer.prepare(
                    &self.device,
                    &self.queue,
                    &mut encoder,
                    &self.heap,
                    resource_manager,
                    core,
                    DrawTarget::Surface(draw.surface),
                    &cameras,
                    &camera_slots,
                    target,
                    target_size,
                    clip,
                    &effects,
                    frame,
                )
            };

            // マスクは前のフレームの中身を残さず、毎フレーム描き直す。ずらさない
            let mut per_mask = HashMap::new();

            for mask in draw.masks {
                let layer = mask_layers[&mask.target];
                let views: Vec<_> = mask
                    .views
                    .iter()
                    .map(|view| {
                        prepare_view(view, mask_target, Vector2f::ZERO, render::ClipContext { masks: render::clip::MaskSource::MaskPass, masks_view: None })
                    })
                    .collect();

                per_mask.insert(layer, (mask.views, views));
            }

            let per_surface: Vec<_> = draw
                .views
                .iter()
                .map(|view| prepare_view(view, target, jitter, render::ClipContext { masks: render::clip::MaskSource::Surface(mask_layers), masks_view }))
                .collect();

            prepared.push(per_surface);
            prepared_masks.push(per_mask);
        }

        // 6. 描画：先に色の絵を渡された順に描く（§10 色の絵）
        for (draw, per_target) in color_targets.iter().zip(&prepared_colors) {
            let entry = self.color_targets.get(draw.target.0).expect("end_frame の最初に確かめた");
            let mut load = match draw.clear_color {
                Some(color) => wgpu::LoadOp::Clear(to_wgpu_color(color)),
                None => wgpu::LoadOp::Load,
            };
            // MSAA の色の絵は、読む所の絵へまとめる（写す・読むのは、まとめた方。§10 色の絵のアンチエイリアス）
            // まとめるのは、まとめた絵が要る所だけ（resolve が true のパス）：写し（backdrop）の直前のパスと、その色の絵の最後のパス
            // MSAA の絵はパスをまたいで残る（StoreOp::Store）ため、途中のパスでまとめなくても最後の絵は同じ
            fn begin<'e>(
                encoder: &'e mut wgpu::CommandEncoder,
                entry: &ColorTargetEntry,
                load: wgpu::LoadOp<wgpu::Color>,
                resolve: bool,
            ) -> wgpu::RenderPass<'e> {
                let (view, resolve_target) = entry.attachment();
                let resolve_target = resolve_target.filter(|_| resolve);

                encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("Lonas color target"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view,
                        depth_slice: None,
                        resolve_target,
                        ops: wgpu::Operations { load, store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                })
            }

            // backdrop の物の前で描画のパスを区切り、ここまでの中身を写す（§10 ここまで描いた物の写し）
            // 先にパスを並べ、次のパスの前に写すか・最後のパスかを見て、まとめる所を決める
            let passes: Vec<_> = draw
                .views
                .iter()
                .zip(per_target)
                .filter_map(|(view, prepared)| prepared.as_ref().map(|prepared| (view, prepared)))
                .flat_map(|(view, prepared)| {
                    render::Renderer::segments(prepared).into_iter().map(move |(copy_before, batches)| (view, prepared, copy_before, batches))
                })
                .collect();

            for (index, (view, prepared, copy_before, batches)) in passes.iter().enumerate() {
                let manager = draw_managers[index_of[&view.manager]].core();

                if *copy_before {
                    if matches!(load, wgpu::LoadOp::Clear(_)) {
                        // この後すぐ写すため、まとめる
                        drop(begin(&mut encoder, entry, load, true));
                        load = wgpu::LoadOp::Load;
                    }

                    entry.copy_to_backdrop(&mut encoder);
                }

                let resolve = passes.get(index + 1).is_none_or(|next| next.2);
                let mut pass = begin(&mut encoder, entry, load, resolve);
                load = wgpu::LoadOp::Load;
                self.renderer.draw_batches(&mut pass, &self.heap, manager, prepared, batches.clone());
            }

            // 描く物がなくても消す
            if matches!(load, wgpu::LoadOp::Clear(_)) {
                drop(begin(&mut encoder, entry, load, true));
            }
        }

        // 渡されたサーフェスごと → アンチエイリアスの後処理
        let mut presented = Vec::new();

        for ((draw, per_surface), per_mask) in surfaces.iter().zip(&prepared).zip(&prepared_masks) {
            // end_frame の最初に確かめたため、必ずある
            let surface = self.surfaces.get_mut(draw.surface.0).expect("存在しない SurfaceId です");
            let Some(acquired) = surface.acquire() else { continue };

            // マスク：消してから、渡された DrawView を描く（§10 切り取り）
            if let Some(textures) = surface.masks.textures() {
                for (layer, layer_view) in textures.layer_views.iter().enumerate() {
                    let draws = per_mask.get(&(layer as u32));
                    let view_count = draws.map_or(0, |(views, _)| views.len());
                    // パスの間だけ持つ絵は、次のパスへ残らない。全部の DrawView を 1 つのパスで描く
                    let merged = textures.transient && textures.multisampled.is_some();
                    let pass_count = if merged { 1 } else { view_count.max(1) };

                    for index in 0..pass_count {
                        // MSAA の絵をレイヤーへまとめるのは、そのレイヤーの最後のパスだけ（途中でまとめても、次のパスが上書きする）
                        let (view, resolve_target) = match &textures.multisampled {
                            Some(multisampled) => (multisampled, (index + 1 == pass_count).then_some(layer_view)),
                            None => (layer_view, None),
                        };
                        let load = if index == 0 { wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT) } else { wgpu::LoadOp::Load };
                        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                            label: Some("Lonas mask"),
                            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                                view,
                                depth_slice: None,
                                resolve_target,
                                ops: wgpu::Operations { load, store: if merged { wgpu::StoreOp::Discard } else { wgpu::StoreOp::Store } },
                            })],
                            depth_stencil_attachment: None,
                            timestamp_writes: None,
                            occlusion_query_set: None,
                            multiview_mask: None,
                        });

                        let range = if merged { 0..view_count } else { index..(index + 1).min(view_count) };

                        if let Some((views, prepared)) = draws {
                            for (view, prepared) in views[range.clone()].iter().zip(&prepared[range]) {
                                let Some(prepared) = prepared else { continue };
                                let manager = draw_managers[index_of[&view.manager]].core();
                                self.renderer.draw(&mut pass, &self.heap, manager, prepared);
                            }
                        }
                    }
                }
            }
            let draws_3d = draw.views.iter().any(|view| draw_managers[index_of[&view.manager]].core_ref().dimension == Dimension::Three);
            // MSAA の絵をパスの間だけ持てるのは、消してから 1 つのパスで描き切れる時だけ（§11 MSAA の絵をパスの間だけ持つ）
            // 3D は DrawView ごとに深度を消すため、ほかの DrawView と 1 つのパスにできない
            let transient = surface.transient_msaa
                && render::antialiasing::sample_count(surface.anti_aliasing) > 1
                && draw.clear_color.is_some()
                && (!draws_3d || draw.views.len() == 1);
            let recreated = surface.prepare_targets(&self.device, motion_format, draws_3d, transient);
            let history_valid = !recreated && !surface.history_invalidated;
            let format = surface.format();
            // 倍率が 1 でなければ、サーフェスでなく小さい絵に描き、最後に引き伸ばす（§11 描く解像度）
            let (targets, draw_view) = surface.targets_and_view(&acquired);
            let mut color_load = match draw.clear_color {
                Some(color) => wgpu::LoadOp::Clear(to_wgpu_color(color)),
                None => wgpu::LoadOp::Load,
            };
            let mut motion_load = wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT);

            // DrawView ごとに描画のパスを分ける。3D は各 DrawManager3D の最初に深度をクリアする（§10）
            // MSAA の絵をパスの間だけ持つ時は、全部の DrawView を 1 つのパスで描く
            let pass_count = if transient { 1 } else { draw.views.len().max(1) };

            for index in 0..pass_count {
                let manager = draw.views.get(index).map(|view| draw_managers[index_of[&view.manager]].core());
                let pass_targets = targets.pass_targets(draw_view);
                let depth_attachment = match &manager {
                    Some(manager) if manager.dimension == Dimension::Three => Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &targets.depth.as_ref().expect("3D を描くサーフェスには深度がある").1,
                        // Reversed-Z のため、奥（0.0）でクリアする（§11 深度バッファ）
                        depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(0.0), store: wgpu::StoreOp::Store }),
                        stencil_ops: None,
                    }),
                    _ => None,
                };
                // MSAA の絵をサーフェスへまとめる（resolve）のは、最後のパスだけ。DrawView ごとにまとめると、
                // 画面いっぱいのまとめを DrawView の数だけ繰り返す。MSAA の絵はパスをまたいで残るため、最後の絵は同じ
                let resolve_target = pass_targets.resolve.filter(|_| index + 1 == pass_count);
                let mut attachments = vec![Some(wgpu::RenderPassColorAttachment {
                    view: pass_targets.color,
                    depth_slice: None,
                    resolve_target,
                    ops: wgpu::Operations { load: color_load, store: if transient { wgpu::StoreOp::Discard } else { wgpu::StoreOp::Store } },
                })];

                // TAA：動きのベクトル。書かないシェーダーの部分は 0（動いていない）
                if let Some(motion) = pass_targets.motion {
                    attachments.push(Some(wgpu::RenderPassColorAttachment {
                        view: motion,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: motion_load, store: wgpu::StoreOp::Store },
                    }));
                }

                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("Lonas draw"),
                    color_attachments: &attachments,
                    depth_stencil_attachment: depth_attachment,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });

                // 画面の色のクリアは、そのサーフェスの最初の DrawManager* の描画の前だけ
                color_load = wgpu::LoadOp::Load;
                motion_load = wgpu::LoadOp::Load;

                if let (Some(manager), Some(Some(prepared))) = (manager, per_surface.get(index)) {
                    self.renderer.draw(&mut pass, &self.heap, manager, prepared);
                }

                // 1 つのパスにまとめた時の、2 つ目からの DrawView
                if transient {
                    for (view, prepared) in draw.views.iter().zip(per_surface).skip(1) {
                        let Some(prepared) = prepared else { continue };
                        self.renderer.draw(&mut pass, &self.heap, draw_managers[index_of[&view.manager]].core(), prepared);
                    }
                }
            }

            self.renderer.post_process(&self.device, &self.queue, &mut encoder, targets, draw_view, format, &self.config.taa, history_valid);

            if let Some(scaled) = surface.scaled_view() {
                self.renderer.upscale(&self.device, &mut encoder, scaled, &acquired.view, format);
            }

            surface.history_invalidated = false;
            presented.extend(acquired.surface_texture);
        }

        // フレームの途中で失われた場合は、記録した命令を送らずに捨てる
        if let Err(error) = self.check_device() {
            self.abandon_frame(draw_managers);
            return Err(error);
        }

        // 7. 送信：submit を 1 回行い、各サーフェスを present する
        self.queue.submit([encoder.finish()]);

        for texture in presented {
            self.queue.present(texture);
        }

        // 8. 後片付け
        let manager_ids: Vec<ManagerId> = draw_managers.iter_mut().map(|manager| manager.core().id).collect();
        self.heap.collect_garbage(frame, self.config.gc_unused_frames, &manager_ids);
        self.renderer.collect_unused(frame, self.config.gc_unused_frames);

        for manager in draw_managers.iter_mut().map(|manager| manager.core()) {
            manager.staging.recall(frame);
            // しばらく書き込みに使わなかった staging バッファを手放す（§6 転送：使わないチャンクを手放す）
            manager.staging.trim(frame, self.config.gc_unused_frames);
            manager.finish_frame();
            manager.collect_unused_resources(frame, self.config.gc_unused_frames);
            manager.receive_reclaimed(self.heap.take_reclaimed(manager.id));

            for (kind, handle) in manager.take_dropped() {
                self.heap.release(kind, handle);
            }
        }

        self.frame.end();

        Ok(())
    }

    fn check_device(&self) -> Result<(), LonasError> {
        match &*self.device_lost.lock().unwrap_or_else(PoisonError::into_inner) {
            Some(reason) => Err(LonasError::DeviceLost { reason: reason.clone() }),
            None => Ok(()),
        }
    }

    // デバイスが失われたフレームを終える。GPU には触れず、次の begin_frame と Object* の end が使える状態にだけ戻す
    fn abandon_frame(&mut self, draw_managers: &mut [&mut dyn DrawManager]) {
        for manager in draw_managers.iter_mut().map(|manager| manager.core()) {
            manager.finish_frame();
        }

        self.frame.end();
    }

    // テストで、デバイスが失われた状態にする（wgpu には喪失を起こす公開の手段がない）
    #[cfg(test)]
    pub(crate) fn simulate_device_lost(&self, message: &str) {
        record_device_lost(&self.device_lost, wgpu::DeviceLostReason::Unknown, message.to_string());
    }

    // 色の絵の MSAA の数を使えるか。1 はいつも使える
    fn check_color_target_samples(&self, samples: u32) -> Result<(), LonasError> {
        if samples == 1 {
            return Ok(());
        }
        let adapter_specific = self.device.features().contains(wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES);
        let flags = self.adapter.get_texture_format_features(color_target::COLOR_TARGET_FORMAT).flags;
        let usable = |count: u32| (adapter_specific || !features::sample_count_needs_optional(count)) && flags.sample_count_supported(count);

        if usable(samples) {
            Ok(())
        } else {
            let supported = flags.supported_sample_counts().into_iter().filter(|&count| usable(count)).collect();

            Err(LonasError::UnsupportedSampleCount { requested: samples, supported })
        }
    }

    fn check_anti_aliasing(&self, anti_aliasing: AntiAliasing) -> Result<(), LonasError> {
        let AntiAliasing::Msaa { sample_count } = anti_aliasing else { return Ok(()) };
        // サーフェスは sRGB のフォーマットのため、その代表で調べる
        // アダプターが使えても、機能を頼めなかったデバイスでは 1 と 4 しか使えない（頼まずに使うと wgpu の検証で止まる）
        // 深度とマスクの絵も同じ数で作るため、そのフォーマットも調べる
        let adapter_specific = self.device.features().contains(wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES);
        let flags = [wgpu::TextureFormat::Bgra8UnormSrgb, render::pipeline::DEPTH_FORMAT, mask::MASK_FORMAT].map(|format| self.adapter.get_texture_format_features(format).flags);
        let usable = |count: u32| {
            (adapter_specific || !features::sample_count_needs_optional(count)) && flags.iter().all(|flags| flags.sample_count_supported(count))
        };

        if usable(sample_count) {
            Ok(())
        } else {
            let supported = flags[0].supported_sample_counts().into_iter().filter(|&count| usable(count)).collect();

            Err(LonasError::UnsupportedSampleCount { requested: sample_count, supported })
        }
    }

    // 別の GpuContext の ID と削除済みの ID を、別の文言で panic する（§9 誤用時は panic）
    fn check_surface(&self, id: SurfaceId) {
        assert!(self.surfaces.owns(id.0), "別の GpuContext の SurfaceId です");
        assert!(self.surfaces.get(id.0).is_some(), "削除済みの SurfaceId です");
    }

    fn surface(&self, id: SurfaceId) -> &SurfaceState {
        self.check_surface(id);
        self.surfaces.get(id.0).expect("check_surface で確かめた")
    }

    fn surface_mut(&mut self, id: SurfaceId) -> &mut SurfaceState {
        self.check_surface(id);
        self.surfaces.get_mut(id.0).expect("check_surface で確かめた")
    }

    // ---- DrawManager* / Object* が使う ----

    pub(crate) fn issue_manager_id(&mut self) -> ManagerId {
        self.next_manager_id += 1;

        ManagerId(self.next_manager_id - 1)
    }

    pub(crate) fn frame_clock(&self) -> FrameClock {
        self.frame.clone()
    }

    // OS が GPU の上に持つ絵（ExternalImage）を、CPU を通さずにテクスチャとして包む（§11 外の GPU の絵）
    // 返した ExternalFrame を ResourceManager::register_external_texture / update_external_texture に渡す
    // バックエンドと絵の組み合わせが使えない・絵の形が違う時は Err(UnsupportedExternalImage)。使う側は CPU の道に戻る
    pub fn import_external_image(&self, image: ExternalImage) -> Result<ExternalFrame, LonasError> {
        external::import(&self.device, image)
    }

    pub(crate) fn device(&self) -> &wgpu::Device {
        &self.device
    }

    #[cfg(test)]
    pub(crate) fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }

    #[cfg(test)]
    pub(crate) fn heap(&self) -> &Heap {
        &self.heap
    }

    #[cfg(test)]
    pub(crate) fn renderer(&self) -> &Renderer {
        &self.renderer
    }

    // ウィンドウのない描画先を足す（§11 ウィンドウのない描き先）。描いた画像を read_pixels で読み戻せる
    // ウィンドウのサーフェスと同じく SurfaceDraw で描き、remove_surface で消す。形式は Rgba8UnormSrgb、アンチエイリアスなしで始まる
    // 次の begin_frame から描ける（フレームの途中で足した物は、そのフレームの end_frame には渡さない）
    // 幅・高さが 0、またはアダプターの上限を超えると panic
    pub fn add_offscreen(&mut self, width: u32, height: u32) -> SurfaceId {
        let limit = self.device.limits().max_texture_dimension_2d;

        assert!(width > 0 && height > 0, "ウィンドウのない描き先の大きさが 0 です（{width} x {height}）");
        assert!(width <= limit && height <= limit, "ウィンドウのない描き先が大きすぎます（{width} x {height}。上限 {limit}）");

        SurfaceId(self.surfaces.insert(SurfaceState::new_offscreen(&self.device, width, height)))
    }

    // テストで、この GpuContext が発行した形の SurfaceId を作る
    #[cfg(test)]
    pub(crate) fn surface_id_for_test(&self, index: u32) -> SurfaceId {
        SurfaceId(crate::slots::SlotId { owner: self.surfaces.owner(), index, generation: 0 })
    }

    // テストで、サーフェスに描くための絵を持っているか
    #[cfg(test)]
    pub(crate) fn has_surface_targets(&self, surface: SurfaceId) -> bool {
        self.surface(surface).has_targets()
    }

    #[cfg(test)]
    pub(crate) fn surface_masks(&self, surface: SurfaceId) -> &mask::SurfaceMasks {
        &self.surface(surface).masks
    }

    // テストで、描く解像度の小さい絵の大きさ（倍率が 1 なら None）
    #[cfg(test)]
    pub(crate) fn scaled_size(&self, surface: SurfaceId) -> Option<(u32, u32)> {
        self.surface(surface).scaled_size()
    }

    // add_offscreen の描き先に描いた画像を読み戻す。左上から行の順、1 画素は RGBA（sRGB の値。アルファを掛けた色かどうかは描いた物による）
    // 直前の end_frame までに描いた物が入る。GPU の処理が終わるまで待つので、毎フレーム呼ぶ物ではない（絵を撮る時だけ）
    // ウィンドウのサーフェスを渡すと panic
    pub fn read_pixels(&self, surface: SurfaceId) -> Vec<[u8; 4]> {
        self.check_surface(surface);

        self.surface(surface).read_pixels(&self.device, &self.queue)
    }

    pub(crate) fn config(&self) -> &LonasConfig {
        &self.config
    }

    // 使っている GPU の名前（ドライバーが名乗るもの。例：「NVIDIA GeForce RTX 4070」）（§8 使う GPU の選び方）
    // 設定の画面に「今使っている物」を出す用途。名乗らない環境では空のこともある
    pub fn adapter_name(&self) -> String {
        self.adapter.get_info().name
    }

    // 実際に選ばれた API（§8）。LonasConfig::backend が Auto でも、選ばれた物を返す（Auto は返さない）
    pub fn backend(&self) -> Backend {
        from_wgpu_backend(self.adapter.get_info().backend)
    }
}

// Lonas の PowerPreference を wgpu のものにする（§8 使う GPU の選び方）
fn to_wgpu_power_preference(preference: PowerPreference) -> wgpu::PowerPreference {
    match preference {
        // wgpu の None：電力で並べ替えず、見つけた順の最初の物を使う
        PowerPreference::Auto => wgpu::PowerPreference::None,
        PowerPreference::LowPower => wgpu::PowerPreference::LowPower,
        PowerPreference::HighPerformance => wgpu::PowerPreference::HighPerformance,
    }
}

// 選ばれたアダプターの API。Lonas が頼めるのは Vulkan / DirectX 12 / Metal / OpenGL だけのため、ほかは来ない
fn from_wgpu_backend(backend: wgpu::Backend) -> Backend {
    match backend {
        wgpu::Backend::Vulkan => Backend::Vulkan,
        wgpu::Backend::Dx12 => Backend::DirectX12,
        wgpu::Backend::Metal => Backend::Metal,
        wgpu::Backend::Gl => Backend::OpenGl,
        other => unreachable!("Lonas が頼まない API のアダプターです: {other:?}"),
    }
}

// GPU のメモリをまとめて取る区画の大きさ（最初の区画と、増やした時の上限）
fn memory_block_size(backend: wgpu::Backend) -> std::ops::Range<u64> {
    match backend {
        // 区画の大きさがそのままプロセスのメモリに数えられる。小さい区画を足していく方が余りが少ない
        // 区画に入らない大きい絵は、ちょうどの大きさで取られる
        wgpu::Backend::Dx12 => 16 << 20..32 << 20,
        // これより小さく始めると、Vulkan では 4K の絵 1 枚（33 MB）が CPU から書く区画に入らず、毎フレームの確保でとても遅くなる（動画で 120 → 47 fps だった）
        _ => 80 << 20..128 << 20,
    }
}

fn create_instance(backend: Backend, alpha_mode: AlphaMode) -> wgpu::Instance {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();

    descriptor.backends = match backend {
        Backend::Auto => wgpu::Backends::all(),
        Backend::Vulkan => wgpu::Backends::VULKAN,
        Backend::DirectX12 => wgpu::Backends::DX12,
        Backend::Metal => wgpu::Backends::METAL,
        Backend::OpenGl => wgpu::Backends::GL,
    };

    // DirectX 12 は HWND から作った描画先だと Opaque しか使えない。透かすときは Visual から作る（§8 サーフェスの重ね方）
    if alpha_mode != AlphaMode::Opaque {
        descriptor.backend_options.dx12.presentation_system = wgpu::Dx12SwapchainKind::DxgiFromVisual;
    }

    wgpu::Instance::new(descriptor)
}

// アダプターの上限による設定の検査。超えていれば Err（環境に起因、§11 エラーの方針）
fn check_limits(config: &LonasConfig, limits: &wgpu::Limits) -> Result<(), LonasError> {
    let checks = [
        ("texture_atlas.size（max_texture_dimension_2d）", config.texture_atlas.size as u64, limits.max_texture_dimension_2d as u64),
        (
            "texture_atlas.separate の max_size（max_texture_dimension_2d）",
            config.texture_atlas.separate.map_or(0, |separate| separate.max_size) as u64,
            limits.max_texture_dimension_2d as u64,
        ),
        ("texture_atlas.max_layers（max_texture_array_layers）", config.texture_atlas.max_layers as u64, limits.max_texture_array_layers as u64),
        ("glyph_atlas.size（max_texture_dimension_2d）", config.glyph_atlas.size as u64, limits.max_texture_dimension_2d as u64),
        ("glyph_atlas.max_layers（max_texture_array_layers）", config.glyph_atlas.max_layers as u64, limits.max_texture_array_layers as u64),
        // group は 0 から数えるため、使う数は最大の番号 + 1
        ("BindingConfig の group（max_bind_groups）", config.bindings.max_group() as u64 + 1, limits.max_bind_groups as u64),
    ];

    match checks.into_iter().find(|&(_, requested, max)| requested > max) {
        Some((limit, requested, max)) => Err(LonasError::LimitExceeded { limit, requested, max }),
        None => Ok(()),
    }
}

// sRGB の Color を、線形の値として wgpu に渡す（§11 色）
fn to_wgpu_color(color: Color) -> wgpu::Color {
    let [r, g, b, a] = color.to_linear();

    wgpu::Color { r: r as f64, g: g as f64, b: b as f64, a: a as f64 }
}

// デバイスの喪失を記録する。最初の理由を残す
// Destroyed は GpuContext を drop したときのもので、喪失として扱わない（Lonas 以外は device.destroy を呼べない）
fn record_device_lost(state: &Mutex<Option<String>>, reason: wgpu::DeviceLostReason, message: String) {
    if reason == wgpu::DeviceLostReason::Destroyed {
        return;
    }

    let message = if message.is_empty() { "原因は分かりません".to_string() } else { message };
    state.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert(message);
}

// 渡されたサーフェスのどれかが TAA を使うか
fn surfaces_use_taa(surfaces: &Slots<SurfaceState>, used: &HashSet<SurfaceId>) -> bool {
    used.iter().any(|id| surfaces.get(id.0).is_some_and(|surface| surface.anti_aliasing == AntiAliasing::Taa))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resource::ResourceConfig;
    use crate::config::tests::sample_config;

    // GPU のアダプターがない環境（CI など）では飛ばす
    fn headless() -> Option<GpuContext> {
        match GpuContext::new_headless(sample_config()) {
            Ok(context) => Some(context),
            Err(error) => {
                eprintln!("GPU を使うテストを飛ばします: {error}");
                None
            }
        }
    }

    #[test]
    fn frames_run_repeatedly_without_surface() {
        let Some(mut gpu) = headless() else { return };
        let mut resources = ResourceManager::new(ResourceConfig::for_tests());

        for frame in 1..=3 {
            gpu.begin_frame();
            assert_eq!(gpu.frame.state().number, frame);
            gpu.end_frame(&mut resources, &[], &mut []).unwrap();
        }
    }

    // begin_frame / end_frame の誤用の panic は frame.rs のテストで確かめる（GPU を使わずに済むため）

    fn panic_message(f: impl FnOnce()) -> String {
        let error = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).expect_err("panic しませんでした");

        error.downcast_ref::<String>().cloned().or_else(|| error.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default()
    }

    fn draw(surface: SurfaceId) -> SurfaceDraw<'static> {
        SurfaceDraw { surface, clear_color: Some(Color::new(1.0, 0.0, 0.0, 1.0)), views: &[], masks: &[] }
    }

    #[test]
    fn other_context_surface_panics() {
        let Some(mut gpu) = headless() else { return };
        let mut resources = ResourceManager::new(ResourceConfig::for_tests());
        let own = gpu.add_offscreen(4, 4);
        // 番号と世代は同じで、発行元だけが違う ID（2 つ目の GpuContext はテストのロックで同時に作れないため、直接作る）
        let other = SurfaceId(crate::slots::SlotId { owner: own.0.owner.wrapping_add(1), ..own.0 });

        assert!(panic_message(|| { gpu.surface_size(other); }).contains("別の GpuContext"));
        assert!(panic_message(|| gpu.remove_surface(other)).contains("別の GpuContext"));

        gpu.begin_frame();
        assert!(panic_message(|| { let _ = gpu.end_frame(&mut resources, &[draw(other)], &mut []); }).contains("別の GpuContext"));
    }

    #[test]
    fn removed_surface_id_is_rejected_after_reuse() {
        let Some(mut gpu) = headless() else { return };
        let mut resources = ResourceManager::new(ResourceConfig::for_tests());
        let old = gpu.add_offscreen(4, 4);

        gpu.remove_surface(old);
        assert!(panic_message(|| { gpu.surface_size(old); }).contains("削除済み"));
        assert!(panic_message(|| gpu.remove_surface(old)).contains("削除済み"));

        // 番号は再利用されるが、古い ID は使えない
        let new = gpu.add_offscreen(8, 8);
        assert_eq!(new.0.index, old.0.index);
        assert_eq!(gpu.surface_size(new), Vector2f::new(8.0, 8.0));

        gpu.begin_frame();
        gpu.end_frame(&mut resources, &[draw(new)], &mut []).unwrap();
        assert!(gpu.read_pixels(new).iter().all(|&pixel| pixel == [255, 0, 0, 255]));

        gpu.begin_frame();
        assert!(panic_message(|| { let _ = gpu.end_frame(&mut resources, &[draw(old)], &mut []); }).contains("削除済み"));
    }

    #[test]
    fn device_lost_is_reported_every_frame() {
        let Some(mut gpu) = headless() else { return };
        let mut resources = ResourceManager::new(ResourceConfig::for_tests());
        let surface = gpu.add_offscreen(4, 4);

        gpu.begin_frame();
        gpu.end_frame(&mut resources, &[draw(surface)], &mut []).unwrap();
        gpu.simulate_device_lost("テストで失わせた");

        // 一度だけでなく、以降のフレームも毎回 Err を返す。begin_frame はそのまま使える
        for _ in 0..2 {
            gpu.begin_frame();
            let green = SurfaceDraw { surface, clear_color: Some(Color::new(0.0, 1.0, 0.0, 1.0)), views: &[], masks: &[] };

            match gpu.end_frame(&mut resources, &[green], &mut []) {
                Err(LonasError::DeviceLost { reason }) => assert_eq!(reason, "テストで失わせた"),
                other => panic!("DeviceLost になりませんでした: {other:?}"),
            }
        }

        // 失われた後のフレームは GPU に送らないため、画面は最初の赤のまま
        assert!(gpu.read_pixels(surface).iter().all(|&pixel| pixel == [255, 0, 0, 255]));
    }

    #[test]
    fn device_lost_records_first_reason_and_ignores_destroy() {
        let state = Mutex::new(None);

        // GpuContext の drop による Destroyed は喪失ではない
        record_device_lost(&state, wgpu::DeviceLostReason::Destroyed, "dropped".to_string());
        assert_eq!(*state.lock().unwrap(), None);

        record_device_lost(&state, wgpu::DeviceLostReason::Unknown, String::new());
        record_device_lost(&state, wgpu::DeviceLostReason::Unknown, "2 回目".to_string());
        assert_eq!(state.lock().unwrap().as_deref(), Some("原因は分かりません"));
    }

    #[test]
    fn limits_are_checked() {
        let limits = wgpu::Limits::default();
        let mut config = sample_config();

        assert!(check_limits(&config, &limits).is_ok());

        config.texture_atlas.size = limits.max_texture_dimension_2d + 1;
        assert!(matches!(check_limits(&config, &limits), Err(LonasError::LimitExceeded { .. })));

        let mut config = sample_config();
        config.bindings.previous_instances.group = limits.max_bind_groups;
        assert!(matches!(check_limits(&config, &limits), Err(LonasError::LimitExceeded { .. })));
    }

    #[test]
    fn power_preference_maps_to_wgpu() {
        assert_eq!(to_wgpu_power_preference(PowerPreference::Auto), wgpu::PowerPreference::None);
        assert_eq!(to_wgpu_power_preference(PowerPreference::LowPower), wgpu::PowerPreference::LowPower);
        assert_eq!(to_wgpu_power_preference(PowerPreference::HighPerformance), wgpu::PowerPreference::HighPerformance);
    }

    // 選び方ごとに GpuContext を作れ、選ばれた GPU の名前と API を読める
    #[test]
    fn adapter_is_chosen_by_power_preference() {
        for preference in [PowerPreference::Auto, PowerPreference::LowPower, PowerPreference::HighPerformance] {
            let config = LonasConfig { power_preference: preference, ..sample_config() };
            let Ok(gpu) = GpuContext::new_headless(config) else { return };
            let info = gpu.adapter.get_info();

            assert_eq!(gpu.adapter_name(), info.name);
            assert_eq!(gpu.backend(), from_wgpu_backend(info.backend));
            assert_ne!(gpu.backend(), Backend::Auto);
        }
    }

    #[test]
    fn render_scale_is_applied_on_begin_frame_and_checked() {
        let Some(mut gpu) = headless() else { return };
        let surface = gpu.add_offscreen(4, 4);

        gpu.set_render_scale(surface, 0.5);
        assert_eq!(gpu.render_scale(surface), 1.0, "反映は次の begin_frame");
        gpu.begin_frame();
        assert_eq!(gpu.render_scale(surface), 0.5);
        // 面の大きさは倍率によらない
        assert_eq!(gpu.surface_size(surface), Vector2f::new(4.0, 4.0));

        for scale in [0.0, -0.5, 1.5, f32::NAN, f32::INFINITY] {
            assert!(panic_message(|| gpu.set_render_scale(surface, scale)).contains("set_render_scale"), "{scale}");
        }
    }

    #[test]
    fn clear_color_is_linear() {
        let color = to_wgpu_color(Color::new(0.5, 0.0, 1.0, 0.5));

        assert!((color.r - 0.21404).abs() < 1e-4);
        assert_eq!((color.g, color.b, color.a), (0.0, 1.0, 0.5));
    }
}
