// LonasConfig とその中の型（§3・§8・§11）
// すべての項目に既定値を設けない。ユーザーが必ず全項目を指定する（§3 LonasConfig）

use std::collections::HashMap;

pub struct LonasConfig {
    /// 設定の関数が同値で呼ばれたときに log で警告するか（§3）
    pub redundant_call_warning: bool,
    /// インスタンス数がこのフレーム数だけ連続で増加したら警告する。None の場合は警告しない（§7）
    pub instance_growth_warning_frames: Option<u32>,
    /// 用途ごとのメモリ空間の割り当て量（§6）
    pub memory: MemoryConfig,
    /// staging バッファのチャンクの大きさの上限（バイト、§6 転送）。チャンクは 64 KiB から始め、足りない時だけここまで大きくする
    pub staging_chunk_size: u64,
    /// Dynamic 領域が不足したときの拡張倍率（§6）
    /// 拡張後の容量 = max(現在の容量 × この値, 現在の容量 + 必要なサイズ)
    pub dynamic_growth_factor: f32,
    /// このフレーム数だけ end されなかった Object の領域を回収する（§6）
    pub gc_unused_frames: u32,
    /// Static 領域の穴の合計が Static 領域に対してこの割合（0.0〜1.0）を超えたらコンパクションする（§6）
    pub static_compaction_threshold: f32,
    /// blend() を一度も呼ばなかった Object が使うブレンド（§10）
    pub blend_when_unset: Blend,
    /// layer() を一度も呼ばなかった Object2D が属する層（§10）
    pub layer_when_unset: i32,
    /// cull_mode() を一度も呼ばなかった Object が使う背面カリング（§11）
    pub cull_mode_when_unset: CullMode,
    /// シェーダーに公開するバインドグループ・バインディング番号（§11）
    pub bindings: BindingConfig,
    /// 2D の原点・3D の座標系（§11）
    pub coordinate_system: CoordinateSystemConfig,
    /// 2D で視界の外を省く処理を行うか（§11）
    pub culling_2d: bool,
    /// 各サーフェスの最初のアンチエイリアスの方式（§11）
    /// GpuContext::new と add_surface で作るすべてのサーフェスがこの値で始まる。実行中は set_anti_aliasing で変更できる
    pub initial_anti_aliasing: AntiAliasing,
    /// 使う GPU の API（§8）
    pub backend: Backend,
    /// 使う GPU の選び方（§8 使う GPU の選び方）。GpuContext::new の時に決まり、実行中は変えられない
    pub power_preference: PowerPreference,
    /// 各サーフェスの最初の Present mode（§8）。実行中は set_present_mode で変更できる
    pub initial_present_mode: PresentMode,
    /// サーフェスの重ね方（§8 サーフェスの重ね方）。GpuContext::new と add_surface で作るすべてのサーフェスがこの値になる
    /// Opaque 以外では、DirectX 12 の描画先を DirectComposition の Visual から作る（HWND から作ると Opaque しか使えないため）
    pub alpha_mode: AlphaMode,
    /// TAA の細かい値（§11）
    pub taa: TaaConfig,
    /// TextureAtlas の大きさ・レイヤー数など（§11）
    pub texture_atlas: TextureAtlasConfig,
    /// グリフのアトラスの大きさ・レイヤー数など（§13 グリフのアトラス）。text feature によらず持つ
    pub glyph_atlas: GlyphAtlasConfig,
}

pub struct MemoryConfig {
    pub vertex: MemoryCapacity,
    pub index: MemoryCapacity,
    /// インスタンスは常に Dynamic のため、Dynamic の初期量のみ
    pub instance_dynamic_initial_capacity: u64,
    /// uniform の配列（DrawManager × シェーダーごと）の最初の要素数（§6 uniform の領域）
    pub uniform_initial_elements: u32,
}

pub struct MemoryCapacity {
    /// Static 領域の割り当て量（バイト）。超えると panic
    pub static_capacity: u64,
    /// Dynamic 領域の初期の割り当て量（バイト）。不足時のみ拡張
    pub dynamic_initial_capacity: u64,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Blend {
    Opaque,
    Alpha,
    Additive,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum CullMode {
    None,
    Back,
    Front,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct BindingSlot {
    pub group: u32,
    pub binding: u32,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct BindingConfig {
    pub camera: BindingSlot,
    pub instances: BindingSlot,
    pub instance_order: BindingSlot,
    pub atlas_texture: BindingSlot,
    pub atlas_sampler: BindingSlot,
    pub texture_rects: BindingSlot,
    pub uniform: BindingSlot,
    pub previous_camera: BindingSlot,
    pub previous_instances: BindingSlot,
    // グリフのアトラス（§13 グリフのアトラス）
    pub glyph_atlas_r8: BindingSlot,
    pub glyph_atlas_rgba: BindingSlot,
    pub glyph_sampler: BindingSlot,
    pub glyph_rects: BindingSlot,
    // 切り取り（§10 切り取り）。lonas::wgsl::clip が宣言する
    // 物ごとの切り取りの表（var<storage, read> の array<LonasClip>）
    pub clips: BindingSlot,
    // インスタンスごとの切り取りの番号（var<storage, read> の array<u32>。instance_order と同じ並び）
    pub instance_clips: BindingSlot,
    // マスク（texture_2d_array<f32>。描く絵と同じ大きさ（サーフェスの大きさ × 描く解像度の倍率）で、アルファが濃さ）
    pub masks: BindingSlot,
    // Object2D::bind_texture で結ぶテクスチャ（§10 何枚かのテクスチャ）。lonas::wgsl::textures が宣言する
    // この番号から続けて 17 個を使う：binding + 0〜7 は texture_2d<f32>、+ 8〜15 は sampler、+ 16 は var<uniform> の表
    pub textures: BindingSlot,
}


impl BindingConfig {
    // 1 つの場所に 1 つの名前。textures は続けて使う 17 個に分ける
    pub(crate) fn slots(&self) -> Vec<(&'static str, BindingSlot)> {
        let textures = self.textures;
        let texture_slot = |offset: u32| BindingSlot { group: textures.group, binding: textures.binding + offset };
        let mut slots = vec![
            ("camera", self.camera),
            ("instances", self.instances),
            ("instance_order", self.instance_order),
            ("atlas_texture", self.atlas_texture),
            ("atlas_sampler", self.atlas_sampler),
            ("texture_rects", self.texture_rects),
            ("uniform", self.uniform),
            ("previous_camera", self.previous_camera),
            ("previous_instances", self.previous_instances),
            ("glyph_atlas_r8", self.glyph_atlas_r8),
            ("glyph_atlas_rgba", self.glyph_atlas_rgba),
            ("glyph_sampler", self.glyph_sampler),
            ("glyph_rects", self.glyph_rects),
            ("clips", self.clips),
            ("instance_clips", self.instance_clips),
            ("masks", self.masks),
        ];

        slots.extend((0..8).map(|i| ("textures", texture_slot(i))));
        slots.extend((8..16).map(|i| ("texture_samplers", texture_slot(i))));
        slots.push(("texture_info", texture_slot(16)));
        slots
    }

    // bind_texture の i 番のテクスチャ・サンプラーと表の場所
    pub(crate) fn texture_slot(&self, offset: u32) -> BindingSlot {
        BindingSlot { group: self.textures.group, binding: self.textures.binding + offset }
    }

    pub(crate) fn max_group(&self) -> u32 {
        self.slots().iter().map(|(_, slot)| slot.group).max().unwrap_or(0)
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct CoordinateSystemConfig {
    pub origin_2d: Origin2D,
    pub handedness_3d: Handedness,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Origin2D {
    // 左上が原点、y は下向き
    TopLeft,
    // 左下が原点、y は上向き
    BottomLeft,
    // 中央が原点、y は上向き
    Center,
}

// 3D の手系（§11 座標系）
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Handedness {
    // カメラは -Z を向く
    RightHanded,
    // カメラは +Z を向く
    LeftHanded,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum AntiAliasing {
    None,
    Msaa { sample_count: u32 },
    Fxaa,
    Taa,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Backend {
    // wgpu が環境に合わせて選ぶ
    Auto,
    Vulkan,
    DirectX12,
    Metal,
    OpenGl,
}

// GPU が何枚かある環境（ノート PC の内蔵と外付けなど）で、どれを使うか（§8 使う GPU の選び方）
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum PowerPreference {
    // 電力を考えずに選ぶ。wgpu が見つけた順の最初の物（多くの環境で、OS・ドライバーが既定にしている物）
    Auto,
    // 電力の少ない物（多くは内蔵の GPU）を先に選ぶ
    LowPower,
    // 速い物（多くは外付けの GPU）を先に選ぶ
    HighPerformance,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum PresentMode {
    // 垂直同期あり。使えるものを選ぶ（FifoRelaxed → Fifo）
    AutoVsync,
    // 垂直同期なし。使えるものを選ぶ（Immediate → Mailbox → Fifo）
    AutoNoVsync,
    Fifo,
    FifoRelaxed,
    Mailbox,
    Immediate,
}

// サーフェスの色を、OS の合成器がウィンドウの後ろとどう重ねるか（§8 サーフェスの重ね方）
// 透明に塗ったところを透かすには Opaque 以外を選ぶ。Blend::Alpha で透明にクリアした上に描くと、色はアルファを掛けた値になる
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum AlphaMode {
    // 透かさない。すべての環境で使える
    Opaque,
    // 透かす。使えるものを選ぶ（PreMultiplied → PostMultiplied）
    Transparent,
    // 色はアルファを掛けた値として重ねる
    PreMultiplied,
    // 合成器がアルファを掛けて重ねる
    PostMultiplied,
}

pub struct TaaConfig {
    /// 履歴を混ぜる割合の範囲（信頼度が最低のとき〜最高のとき）
    pub history_blend_min: f32,
    pub history_blend_max: f32,
    /// この深度差を超えたら履歴の信頼度を下げる
    pub depth_rejection_threshold: f32,
    /// 分散クリップの範囲の広さ（周囲の色の標準偏差の倍率）
    pub color_rejection_threshold: f32,
    /// 動きのベクトルを書き込む画像のフォーマット
    pub motion_vector_format: MotionVectorFormat,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum MotionVectorFormat {
    Rg16Float,
    Rg32Float,
}

#[derive(Copy, Clone, Debug, PartialEq)]
pub struct TextureAtlasConfig {
    /// 1 レイヤーの幅・高さ（画素、正方形）
    pub size: u32,
    /// 最初に作るレイヤー数
    pub initial_layers: u32,
    /// レイヤー数の上限。満ちたら register_texture / register_texture_rgba が Err(TextureAtlasFull)
    pub max_layers: u32,
    /// 各テクスチャの周りの余白（画素）。mip_level_count に合わせて切り上げる
    pub padding: u32,
    /// ミップマップの段数。1 ならミップマップなし
    pub mip_level_count: u32,
    /// 拡大・縮小時の補間
    pub filter: FilterMode,
    /// 大きいテクスチャを、レイヤーに詰めずに 1 枚ずつ置く。None ならすべてレイヤーに詰める
    pub separate: Option<SeparateTextureConfig>,
}

/// アトラスに詰めず、そのテクスチャだけの画像に置くもの（§11 1 枚ずつ置くテクスチャ）
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct SeparateTextureConfig {
    /// 画素の数（幅 × 高さ）がこれ以上なら 1 枚ずつ置く。1 レイヤーに収まらないものも 1 枚ずつ置く
    pub min_pixels: u32,
    /// 1 枚ずつ置くテクスチャの、余白を含めた幅・高さの上限（画素）。超えたら Err(TextureTooLarge)
    pub max_size: u32,
}

// グリフのアトラス（§13 グリフのアトラス）。フォーマット（R8Unorm / Rgba8Unorm）ごとに 1 つずつ作る
pub struct GlyphAtlasConfig {
    /// 1 レイヤーの幅・高さ（画素、正方形）
    pub size: u32,
    /// フォーマットごとに最初に作るレイヤー数
    pub initial_layers: u32,
    /// フォーマットごとのレイヤー数の上限。超えたら使わなかったグリフを追い出す
    pub max_layers: u32,
    /// 各グリフの周りの余白（画素）
    pub padding: u32,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum FilterMode {
    Nearest,
    Linear,
}

impl LonasConfig {
    // 値の検査（GpuContext::new で行う）。不正なら panic（§3）
    // アダプターの上限による検査は、アダプターを得た後に GpuContext が行う
    pub(crate) fn validate(&self) {
        assert!(
            (0.0..=1.0).contains(&self.static_compaction_threshold),
            "static_compaction_threshold は 0.0〜1.0 の範囲で指定してください（{}）",
            self.static_compaction_threshold,
        );
        assert!(
            self.dynamic_growth_factor > 1.0,
            "dynamic_growth_factor は 1.0 より大きくしてください（{}）。拡張しても容量が増えません",
            self.dynamic_growth_factor,
        );
        assert!(
            self.staging_chunk_size > 0 && self.staging_chunk_size.is_multiple_of(4),
            "staging_chunk_size は 0 より大きい 4 の倍数にしてください（{}）",
            self.staging_chunk_size,
        );

        let mut used: HashMap<BindingSlot, &str> = HashMap::new();

        for (name, slot) in self.bindings.slots() {
            if let Some(other) = used.insert(slot, name) {
                panic!(
                    "BindingConfig の {other} と {name} が同じ番号（group {}, binding {}）です",
                    slot.group, slot.binding,
                );
            }
        }

        let atlas = &self.texture_atlas;
        assert!(
            atlas.initial_layers > 0 && atlas.initial_layers <= atlas.max_layers,
            "texture_atlas の initial_layers は 1 以上 max_layers 以下にしてください（{} / {}）",
            atlas.initial_layers,
            atlas.max_layers,
        );

        let max_mip_levels = 32 - atlas.size.max(1).leading_zeros();
        assert!(
            atlas.mip_level_count > 0 && atlas.mip_level_count <= max_mip_levels,
            "texture_atlas の mip_level_count は 1〜{max_mip_levels} にしてください（{}）",
            atlas.mip_level_count,
        );

        let glyph_atlas = &self.glyph_atlas;
        assert!(
            glyph_atlas.initial_layers > 0 && glyph_atlas.initial_layers <= glyph_atlas.max_layers,
            "glyph_atlas の initial_layers は 1 以上 max_layers 以下にしてください（{} / {}）",
            glyph_atlas.initial_layers,
            glyph_atlas.max_layers,
        );

        let taa = &self.taa;
        assert!(
            (0.0..=1.0).contains(&taa.history_blend_min)
                && (0.0..=1.0).contains(&taa.history_blend_max)
                && taa.history_blend_min <= taa.history_blend_max,
            "taa の history_blend_min / history_blend_max は 0.0〜1.0 で、min ≦ max にしてください",
        );
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    // テスト用の設定。値は examples/test1.rs と同じ
    pub(crate) fn sample_config() -> LonasConfig {
        LonasConfig {
            redundant_call_warning: true,
            instance_growth_warning_frames: Some(60),
            memory: MemoryConfig {
                vertex: MemoryCapacity { static_capacity: 1 << 20, dynamic_initial_capacity: 1 << 20 },
                index: MemoryCapacity { static_capacity: 1 << 20, dynamic_initial_capacity: 1 << 20 },
                instance_dynamic_initial_capacity: 1 << 20,
                uniform_initial_elements: 64,
            },
            staging_chunk_size: 1 << 20,
            dynamic_growth_factor: 1.5,
            gc_unused_frames: 120,
            static_compaction_threshold: 0.25,
            blend_when_unset: Blend::Opaque,
            layer_when_unset: 0,
            cull_mode_when_unset: CullMode::Back,
            bindings: BindingConfig {
                camera: BindingSlot { group: 0, binding: 0 },
                instances: BindingSlot { group: 0, binding: 1 },
                instance_order: BindingSlot { group: 0, binding: 2 },
                atlas_texture: BindingSlot { group: 1, binding: 0 },
                atlas_sampler: BindingSlot { group: 1, binding: 1 },
                texture_rects: BindingSlot { group: 1, binding: 2 },
                uniform: BindingSlot { group: 2, binding: 0 },
                previous_camera: BindingSlot { group: 3, binding: 0 },
                previous_instances: BindingSlot { group: 3, binding: 1 },
                glyph_atlas_r8: BindingSlot { group: 1, binding: 3 },
                glyph_atlas_rgba: BindingSlot { group: 1, binding: 4 },
                glyph_sampler: BindingSlot { group: 1, binding: 5 },
                glyph_rects: BindingSlot { group: 1, binding: 6 },
                clips: BindingSlot { group: 0, binding: 3 },
                instance_clips: BindingSlot { group: 0, binding: 4 },
                masks: BindingSlot { group: 1, binding: 7 },
                textures: BindingSlot { group: 2, binding: 1 },
            },
            coordinate_system: CoordinateSystemConfig {
                origin_2d: Origin2D::TopLeft,
                handedness_3d: Handedness::RightHanded,
            },
            culling_2d: true,
            initial_anti_aliasing: AntiAliasing::None,
            backend: Backend::Auto,
            power_preference: PowerPreference::HighPerformance,
            initial_present_mode: PresentMode::AutoVsync,
            alpha_mode: AlphaMode::Opaque,
            taa: TaaConfig {
                history_blend_min: 0.1,
                history_blend_max: 0.95,
                depth_rejection_threshold: 0.01,
                color_rejection_threshold: 1.25,
                motion_vector_format: MotionVectorFormat::Rg16Float,
            },
            texture_atlas: TextureAtlasConfig {
                size: 2048,
                initial_layers: 1,
                max_layers: 4,
                padding: 2,
                mip_level_count: 4,
                filter: FilterMode::Linear,
                separate: None,
            },
            glyph_atlas: GlyphAtlasConfig {
                size: 1024,
                initial_layers: 1,
                max_layers: 4,
                padding: 1,
            },
        }
    }

    #[test]
    fn sample_config_is_valid() {
        sample_config().validate();
    }

    #[test]
    #[should_panic(expected = "static_compaction_threshold")]
    fn rejects_threshold_out_of_range() {
        LonasConfig { static_compaction_threshold: 1.5, ..sample_config() }.validate();
    }

    #[test]
    #[should_panic(expected = "dynamic_growth_factor")]
    fn rejects_growth_factor_not_above_one() {
        LonasConfig { dynamic_growth_factor: 1.0, ..sample_config() }.validate();
    }

    #[test]
    #[should_panic(expected = "staging_chunk_size")]
    fn rejects_unaligned_staging_chunk() {
        LonasConfig { staging_chunk_size: 1001, ..sample_config() }.validate();
    }

    #[test]
    #[should_panic(expected = "camera と uniform が同じ番号")]
    fn rejects_duplicate_binding_slots() {
        let mut config = sample_config();
        config.bindings.uniform = config.bindings.camera;
        config.validate();
    }

    #[test]
    #[should_panic(expected = "mip_level_count")]
    fn rejects_too_many_mip_levels() {
        let mut config = sample_config();
        config.texture_atlas.size = 256; // 作れる段数は 9
        config.texture_atlas.mip_level_count = 10;
        config.validate();
    }

    #[test]
    #[should_panic(expected = "initial_layers")]
    fn rejects_initial_layers_above_max() {
        let mut config = sample_config();
        config.texture_atlas.initial_layers = 5;
        config.validate();
    }
}
