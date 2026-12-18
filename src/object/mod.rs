// Object2D / Object3D（§1・§4・§5・§7・§10）
// 内部は ObjectCore で共通化し、型ごとの差はインスタンスの型・end に渡せる DrawManager* の型・型固有の設定のみ

pub(crate) mod core;
pub(crate) mod instance_slots;
pub(crate) mod stroke;
#[cfg(test)]
mod tests;
pub(crate) mod paint_type;
pub(crate) mod texture_binding;

pub use instance_slots::{InstanceId, ObjectId};
pub use paint_type::{Dash, JointType, PaintType};
pub use texture_binding::{AddressMode, MAX_TEXTURE_BINDINGS, TextureBinding, TextureSource};

use crate::config::{Blend, CullMode};
use crate::draw::{CameraId, DrawManager2D, DrawManager3D};
use crate::gpu::GpuContext;
use crate::instance::{Instance2D, Instance3D};
use crate::draw::ClipSettings;
use crate::gpu::{ColorTargetId, MaskTargetId};
use texture_binding::EffectSettings;
use crate::math::{Rect, RoundedRect, Vector2f, Vector3f};
use crate::memory::MemoryUpdateType;
use crate::resource::{ShaderId, TextureId};
use crate::vertex::Vertex;
use core::{EndContext, ObjectCore};
use paint_type::Winding;

// 2D / 3D で共通のメソッド
macro_rules! object_common {
    ($name:ident, $instance:ty, $draw_manager:ty) => {
        impl $name {
            pub fn begin(&mut self) -> &mut Self {
                self.core.begin();
                self
            }

            // 前フレームの値と比較しながら書き込む（§10 インデックス）
            pub fn index(&mut self, index: u32) -> &mut Self {
                self.core.write_index(index);
                self
            }

            pub fn end(&mut self, draw_manager: &mut $draw_manager) -> &mut Self {
                let camera = self.core.camera.unwrap_or_else(|| draw_manager.default_camera_id());

                // 別の DrawManager* の CameraId・削除済みの CameraId は panic（§5・§11）
                draw_manager.cameras.check(camera);
                let context = EndContext {
                    camera,
                    layer: self.layer_setting(),
                    bounds: self.bounds_setting(),
                    clip: self.clip_setting(),
                    effect: self.effect_setting(),
                };
                self.core.end(&mut draw_manager.core, context);
                self
            }

            // 頂点・インデックス・形の区切りを書き直さずに、このフレームも前に end した時のまま描く（§2 前のフレームのまま描く）
            // begin と end を続けて呼び、前と同じ値を書いたのと同じ。転送はせず、GC には使っていると伝える
            // 設定（shader・uniform・インスタンスなど）を前の end の後に変えていれば、end と同じくそれは反映する
            // begin / end と同じく 1 フレームに 1 回。begin を呼んだフレームに呼ぶと panic
            pub fn keep(&mut self, draw_manager: &mut $draw_manager) -> &mut Self {
                self.core.begin_keep();
                self.end(draw_manager)
            }

            // ---- 高頻度ではないが、描画中でも呼ばれる関数群（§1）----

            pub fn camera(&mut self, id: CameraId) -> &mut Self {
                self.core.set("camera", |core| &mut core.camera, id);
                self
            }

            pub fn memory_update_type(&mut self, memory_update_type: MemoryUpdateType) -> &mut Self {
                self.core.set("memory_update_type", |core| &mut core.memory_update_type, memory_update_type);
                self
            }

            // 頂点（§1 頂点の入力）。前のフレームの同じ位置の頂点と比べながら書き込む。2D でも z は渡したとおりに使う
            // VertexLayout に含まれない要素に 0 以外の値があれば、Object ごとに一度だけ警告して捨てる（§10 頂点の並び方）
            pub fn vertex(&mut self, vertex: Vertex) -> &mut Self {
                self.core.write_vertex(vertex);
                self
            }

            // 以降の vertex() を、新しい形にする（§10 形の区切り）。Fill でも Stroke でも、形ごとに別々に三角形を作る
            // index() を呼んだ形はそのインデックスを使い、呼ばなかった形だけを paint_type で作る（§10 インデックス）
            pub fn begin_shape(&mut self) -> &mut Self {
                self.core.begin_shape();
                self
            }

            // 以降の vertex() を、次の begin_hole() か begin_shape() か end まで、今の形の 1 つの穴の輪郭にする（§10 穴のある多角形）
            // Fill は穴を空けて塗り、Stroke は穴の輪郭も描く
            pub fn begin_hole(&mut self) -> &mut Self {
                self.core.begin_hole();
                self
            }

            pub fn shader(&mut self, shader: ShaderId) -> &mut Self {
                self.core.set("shader", |core| &mut core.shader, shader);
                self
            }

            pub fn texture(&mut self, texture: TextureId) -> &mut Self {
                self.core.set_texture(texture);
                self
            }

            pub fn blend(&mut self, blend: Blend) -> &mut Self {
                self.core.set("blend", |core| &mut core.blend, blend);
                self
            }

            // Stroke の line_width・Dash の値が不正なら panic（§10 線：Stroke）
            pub fn paint_type(&mut self, paint_type: PaintType) -> &mut Self {
                paint_type.validate();
                self.core.set("paint_type", |core| &mut core.paint_type, paint_type);
                self
            }

            pub fn cull_mode(&mut self, cull_mode: CullMode) -> &mut Self {
                self.core.set("cull_mode", |core| &mut core.cull_mode, cull_mode);
                self
            }

            // 高頻度で呼んでよい。同値なら無視し、警告は出さない（§11 uniform）
            pub fn uniform<T: bytemuck::Pod>(&mut self, value: &T) -> &mut Self {
                self.core.set_uniform(bytemuck::bytes_of(value));
                self
            }

            // ---- インスタンス（§7）----

            // 同値でも無視せず、常に追加する（§7 add_instance の同値の扱い）
            pub fn add_instance(&mut self, instance: $instance) -> InstanceId<$instance> {
                self.core.instances.add(instance)
            }

            pub fn update_instance(&mut self, id: InstanceId<$instance>, instance: $instance) {
                self.core.instances.update(id, instance);
            }

            pub fn remove_instance(&mut self, id: InstanceId<$instance>) {
                self.core.instances.remove(id);
            }

            // ---- 状態の取得（§11 Object の状態の取得）----
            // 設定は、設定の関数で指定した値を返す。None は一度も指定していない（end の時点で LonasConfig の *_when_unset などを使う）
            // 設定の関数と名前が重なるため、get_ を付ける

            pub fn get_shader(&self) -> Option<ShaderId> {
                self.core.shader
            }

            pub fn get_texture(&self) -> Option<TextureId> {
                self.core.texture
            }

            // None なら end で DrawManager* の既定のカメラを使う
            pub fn get_camera(&self) -> Option<CameraId> {
                self.core.camera
            }

            pub fn get_blend(&self) -> Option<Blend> {
                self.core.blend
            }

            pub fn get_paint_type(&self) -> Option<PaintType> {
                self.core.paint_type
            }

            pub fn get_cull_mode(&self) -> Option<CullMode> {
                self.core.cull_mode
            }

            pub fn get_memory_update_type(&self) -> Option<MemoryUpdateType> {
                self.core.memory_update_type
            }

            // uniform() で渡した値。None は一度も渡していない。T の大きさが渡した値と違えば panic
            pub fn get_uniform<T: bytemuck::Pod>(&self) -> Option<T> {
                if self.core.uniform.is_empty() {
                    return None;
                }

                assert_eq!(
                    self.core.uniform.len(),
                    size_of::<T>(),
                    "get_uniform の型の大きさが、uniform() で渡した値の大きさと違います",
                );
                Some(bytemuck::pod_read_unaligned(&self.core.uniform))
            }

            // 別の Object* の InstanceId・削除済みの InstanceId は panic（update_instance と同じ、§7）
            pub fn get_instance(&self, id: InstanceId<$instance>) -> $instance {
                self.core.instances.get(id)
            }

            // 削除していないインスタンスの数
            pub fn get_instance_count(&self) -> usize {
                self.core.instances.live_count()
            }

            // このフレームの begin から vertex() で書いた頂点の数。begin で 0 に戻り、end の後も次の begin までは同じ値
            // index() の番号は Object 全体の通し番号のため、begin_shape() の後の形の番号の起点に使える
            pub fn get_written_vertex_count(&self) -> usize {
                self.core.written_vertex_count()
            }

            // このフレームの begin から index() で積んだ数。begin で 0 に戻り、end の後も次の begin までは同じ値
            pub fn get_written_index_count(&self) -> usize {
                self.core.written_index_count()
            }

            // 最後の end の時点の頂点（vertex() で書いたもの）。begin〜end の間は書きかけ
            // Stroke では線の中心の点で、線として作った頂点ではない
            pub fn get_vertices(&self) -> &[Vertex] {
                self.core.vertices()
            }

            // 最後の end の時点で GPU に送るインデックス。index() で書いた形はそのまま、書かなかった形は paint_type で作ったもの
            // Stroke の形は線として作った頂点を指す（index() の形がある場合、線の頂点は元の頂点の後ろに並ぶ）
            pub fn get_indices(&self) -> &[u32] {
                self.core.index_values()
            }

            // この Object* の識別子。new の時に配られ、drop するまで変わらない（§2 Object* の識別子）
            pub fn id(&self) -> ObjectId {
                self.core.id()
            }
        }
    };
}

pub struct Object2D {
    pub(crate) core: ObjectCore<Instance2D>,
    layer: Option<i32>,
    bounding_circle: Option<(Vector2f, f32)>,
    clip: ClipSettings,
    effect: EffectSettings,
}

// clip_rounded に渡せる数（§10 切り取り）
pub const MAX_CLIP_ROUNDED: usize = 4;

pub struct Object3D {
    pub(crate) core: ObjectCore<Instance3D>,
    bounding_sphere: Option<(Vector3f, f32)>,
}

object_common!(Object2D, Instance2D, DrawManager2D);
object_common!(Object3D, Instance3D, DrawManager3D);

impl Object2D {
    // フレーム番号と Object の識別子を受け取る（§2 begin / end の対応）
    pub fn new(gpu: &GpuContext) -> Self {
        Self { core: ObjectCore::new(gpu, Winding::CounterClockwiseXy), layer: None, bounding_circle: None, clip: ClipSettings::default(), effect: EffectSettings::default() }
    }

    // ---- 切り取り（§10 切り取り）。どれも次の end から効き、すべての中に入った所だけを描く ----

    // 四角の外を描かない。座標はカメラと同じ（頂点・インスタンスの位置と同じ物差し）。None で外す
    // 同じ四角の Object2D どうしだけを 1 回の DrawCall にまとめ、描く時に set_scissor_rect で切る（シェーダーによらず効く）
    // 四角を画素に直した範囲が空なら描かない。カメラが回っている時は、四角を囲む画素の四角で切る
    pub fn clip_rect(&mut self, rect: Option<Rect>) -> &mut Self {
        if self.clip.rect == rect {
            self.core.warn_redundant("clip_rect");
        }

        self.clip.rect = rect;
        self
    }

    // 角の丸い四角の外を描かない。座標は clip_rect と同じ。空で外す。MAX_CLIP_ROUNDED（4）つまでで、5 つ目からは捨てて警告する（この Object で 1 回）
    // シェーダーが lonas::wgsl::clip の lonas_clip_coverage を呼ぶ時だけ効く（ResourceManager::shader_uses_clip）
    pub fn clip_rounded(&mut self, rounded: &[RoundedRect]) -> &mut Self {
        if rounded.len() > MAX_CLIP_ROUNDED {
            self.core.warn_once("clip_rounded", "clip_rounded に 5 つ以上の角の丸い四角が渡されました。5 つ目からは使いません");
        }

        let count = rounded.len().min(MAX_CLIP_ROUNDED);
        let mut array = [RoundedRect::default(); MAX_CLIP_ROUNDED];
        array[..count].copy_from_slice(&rounded[..count]);
        self.clip.rounded = array;
        self.clip.rounded_count = count as u8;
        self
    }

    // マスクの濃さ（アルファ）を掛けて描く。invert が true なら 1 − 濃さ（形の外だけを描く）。None で外す
    // マスクは描くサーフェスのもの（GpuContext::create_mask_target）。別のサーフェスのマスク・消したマスクは、マスクなしで描いて警告する
    // シェーダーが lonas_clip_coverage を呼ぶ時だけ効く
    pub fn mask(&mut self, mask: Option<(MaskTargetId, bool)>) -> &mut Self {
        if self.clip.mask == mask {
            self.core.warn_redundant("mask");
        }

        self.clip.mask = mask;
        self
    }

    // GPU の領域を放し、DrawManager2D とのつながりを切る（§10 切り取り：別の DrawManager へ移す）
    // 次の end / keep は、どの DrawManager2D に渡してもよい（初めての end と同じく、領域を取り直してすべてを転送する）
    // 放した領域は次の end_frame の後に解放する（drop と同じ）。このフレームにもう end していれば、このフレームはその DrawManager2D で描く
    pub fn release(&mut self) -> &mut Self {
        self.core.release();
        self
    }

    pub fn get_clip_rect(&self) -> Option<Rect> {
        self.clip.rect
    }

    pub fn get_clip_rounded(&self) -> &[RoundedRect] {
        self.clip.rounded()
    }

    pub fn get_mask(&self) -> Option<(MaskTargetId, bool)> {
        self.clip.mask
    }

    fn clip_setting(&self) -> ClipSettings {
        self.clip
    }

    // ---- 画面の外の色の絵・何枚かのテクスチャ（§10 色の絵）。どれも次の end から効く ----

    // 描き先。None（既定）はサーフェス（SurfaceDraw の views）。Some なら、その色の絵の ColorTargetDraw の views でだけ描く
    // その色の絵を end_frame_with_color_targets で描かないフレームは、どこにも描かない
    pub fn target(&mut self, target: Option<ColorTargetId>) -> &mut Self {
        if self.effect.target == target {
            self.core.warn_redundant("target");
        }

        self.effect.target = target;
        self
    }

    // slot（0〜7）番にテクスチャを結ぶ。None で外す。シェーダーは lonas::wgsl::textures の lonas_sample(slot, uv) で読む
    // 結んだ物は、結び方が同じ物どうしだけを 1 回の DrawCall にまとめる。texture() とは別で、どちらも使える
    // 描いている色の絵・消した色の絵を結んだ所は、透明な黒を読む（Object ごとに 1 回警告する）。解除した TextureId は texture() と同じく end_frame で panic
    pub fn bind_texture(&mut self, slot: usize, binding: Option<TextureBinding>) -> &mut Self {
        assert!(slot < MAX_TEXTURE_BINDINGS, "bind_texture の slot は 0〜{} にしてください（{slot}）", MAX_TEXTURE_BINDINGS - 1);

        if self.effect.textures[slot] == binding {
            self.core.warn_redundant("bind_texture");
        }

        self.effect.textures[slot] = binding;
        self
    }

    // この Object を描く直前の、描き先の中身（ここまでに描いた物）の写しを slot（0〜7）番に結ぶ。None で外す
    // bind_texture の同じ番号より先に使う。端は伸ばし、線形に補間する。描き先が色の絵の時だけ効く（サーフェスでは透明な黒を読み、警告する）
    // 写すたびに描画のパスを区切るため、使う物ごとに 1 回の DrawCall になる
    pub fn backdrop(&mut self, slot: Option<usize>) -> &mut Self {
        if let Some(slot) = slot {
            assert!(slot < MAX_TEXTURE_BINDINGS, "backdrop の slot は 0〜{} にしてください（{slot}）", MAX_TEXTURE_BINDINGS - 1);
        }

        let slot = slot.map(|slot| slot as u8);

        if self.effect.backdrop == slot {
            self.core.warn_redundant("backdrop");
        }

        self.effect.backdrop = slot;
        self
    }

    pub fn get_target(&self) -> Option<ColorTargetId> {
        self.effect.target
    }

    pub fn get_bound_texture(&self, slot: usize) -> Option<TextureBinding> {
        self.effect.textures.get(slot).copied().flatten()
    }

    pub fn get_backdrop(&self) -> Option<usize> {
        self.effect.backdrop.map(usize::from)
    }

    fn effect_setting(&self) -> EffectSettings {
        self.effect
    }

    // 2D のみ。未指定なら LonasConfig::layer_when_unset（§10 描画順）
    pub fn layer(&mut self, layer: i32) -> &mut Self {
        if self.layer == Some(layer) {
            self.core.warn_redundant("layer");
        }

        self.layer = Some(layer);
        self
    }

    // 任意。指定しなければ頂点から自動で計算する（§10 視界の判定に使う大きさ）
    pub fn bounding_circle(&mut self, center: Vector2f, radius: f32) -> &mut Self {
        self.bounding_circle = Some((center, radius));
        self
    }

    // None なら end で LonasConfig::layer_when_unset を使う
    pub fn get_layer(&self) -> Option<i32> {
        self.layer
    }

    // None なら頂点から自動で計算する
    pub fn get_bounding_circle(&self) -> Option<(Vector2f, f32)> {
        self.bounding_circle
    }

    fn layer_setting(&self) -> Option<i32> {
        self.layer
    }

    fn bounds_setting(&self) -> Option<[f32; 4]> {
        self.bounding_circle.map(|(center, radius)| [center.x, center.y, 0.0, radius])
    }
}

impl Object3D {
    pub fn new(gpu: &GpuContext) -> Self {
        Self { core: ObjectCore::new(gpu, Winding::FollowInput), bounding_sphere: None }
    }

    // 任意。指定しなければ頂点から自動で計算する（§10 視界の判定に使う大きさ）
    pub fn bounding_sphere(&mut self, center: Vector3f, radius: f32) -> &mut Self {
        self.bounding_sphere = Some((center, radius));
        self
    }

    // None なら頂点から自動で計算する
    pub fn get_bounding_sphere(&self) -> Option<(Vector3f, f32)> {
        self.bounding_sphere
    }

    fn layer_setting(&self) -> Option<i32> {
        None
    }

    fn clip_setting(&self) -> ClipSettings {
        ClipSettings::default()
    }

    fn effect_setting(&self) -> EffectSettings {
        EffectSettings::default()
    }

    fn bounds_setting(&self) -> Option<[f32; 4]> {
        self.bounding_sphere.map(|(center, radius)| [center.x, center.y, center.z, radius])
    }
}
