// 1 つの Object2D に結ぶテクスチャ（§10 何枚かのテクスチャ）。0〜7 番に、アトラスの絵か色の絵を結び、
// シェーダーは lonas::wgsl::textures の lonas_sample(番号, uv) で読む

use crate::config::FilterMode;
use crate::gpu::ColorTargetId;
use crate::resource::TextureId;

// 結べる数（0〜7 番）
pub const MAX_TEXTURE_BINDINGS: usize = 8;

// 結ぶ絵
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum TextureSource {
    // ResourceManager に登録した絵（アトラスの中）。隣の絵は見えない
    Atlas(TextureId),
    // 画面の外の色の絵（GpuContext::create_color_target）
    ColorTarget(ColorTargetId),
}

impl From<TextureId> for TextureSource {
    fn from(id: TextureId) -> Self {
        Self::Atlas(id)
    }
}

impl From<ColorTargetId> for TextureSource {
    fn from(id: ColorTargetId) -> Self {
        Self::ColorTarget(id)
    }
}

// 0〜1 の外の UV の読み方
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum AddressMode {
    // 端の画素を伸ばす
    #[default]
    ClampToEdge,
    // 繰り返す
    Repeat,
    // 折り返して繰り返す
    MirrorRepeat,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct TextureBinding {
    pub source: TextureSource,
    pub address_u: AddressMode,
    pub address_v: AddressMode,
    // 画素の間の補間。アトラスの絵で mip_level_count が 2 以上なら、Linear はミップマップの間も補間する
    pub filter: FilterMode,
}

impl TextureBinding {
    // 端を伸ばし、線形に補間する
    pub fn new(source: impl Into<TextureSource>) -> Self {
        Self { source: source.into(), address_u: AddressMode::ClampToEdge, address_v: AddressMode::ClampToEdge, filter: FilterMode::Linear }
    }

    // 縦横とも同じ読み方にする
    pub fn address(mut self, mode: AddressMode) -> Self {
        self.address_u = mode;
        self.address_v = mode;
        self
    }

    pub fn filter(mut self, filter: FilterMode) -> Self {
        self.filter = filter;
        self
    }
}

// Object2D の設定を end の時点で写したもの（2D のみ）
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct EffectSettings {
    // 描き先。None はサーフェス
    pub target: Option<ColorTargetId>,
    pub textures: [Option<TextureBinding>; MAX_TEXTURE_BINDINGS],
    // 描く前に、描き先のここまでの中身を写して結ぶ番号
    pub backdrop: Option<u8>,
}

impl EffectSettings {
    // テクスチャか写しを結ぶ（まとめ方とバインドグループが変わる）
    pub(crate) fn binds_textures(&self) -> bool {
        self.backdrop.is_some() || self.textures.iter().any(Option::is_some)
    }
}
