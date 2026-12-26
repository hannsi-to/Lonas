// シェーダー・テクスチャ・フォントの登録（§11 ResourceManager・§13 フォントの登録）
// CPU 側の処理だけを行い、GPU には触れない。GPU 上の実体は end_frame で GpuContext が作る（§11 GPU との分担）
#![allow(dead_code)] // GpuContext 向けの関数は段階 4〜7 で使う

pub(crate) mod shader;
mod texture;

use std::sync::atomic::{AtomicU32, Ordering};

use crate::config::{BindingConfig, TextureAtlasConfig};
use crate::texture::packer::{Placement, ShelfPacker};
use crate::error::LonasError;
use crate::gpu::ExternalFrame;
use crate::vertex::VertexLayout;
use crate::wgsl::Dimension;
use shader::{CheckedShader, ShaderReflection, check_conventions, check_fits, check_wgsl};
use crate::slots::{SlotId, Slots};
#[cfg(feature = "text")]
use crate::text::bitmap::{BitmapCache, BitmapGlyph, BitmapKey, DistanceSettings, Touched};
#[cfg(feature = "text")]
use crate::text::vector::{GlyphShape, ShapeKey, VectorCache, tessellate_glyph};
#[cfg(feature = "text")]
use crate::text::{FontAxis, FontData, FontVariation, TextConfig};
pub use texture::{CompressedFormat, CompressedImage};
pub(crate) use texture::{CompressedData, TextureContents, TextureData};

// ResourceManager ごとの識別子。別の ResourceManager の ID を見分ける（§11 ID）
static NEXT_RESOURCE_MANAGER_ID: AtomicU32 = AtomicU32::new(0);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct ShaderId(SlotId);

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct TextureId(SlotId);

// register_*_with に渡す、テクスチャごとの選び方（§11 ミップマップを作らないテクスチャ）。既定値を設けない（§3）
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct TextureOptions {
    /// ミップマップを作る。`false` は、動画のように毎フレーム中身を替え、ほぼ元の大きさで描く絵のためのもの
    pub mipmaps: bool,
}

#[cfg(feature = "text")]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct FontId(SlotId);

// ResourceManager::new に渡す設定（§11 ResourceManager・§13 CPU 側の設定）。LonasConfig と同じく既定値を設けない（§3）
#[derive(Clone, Debug, PartialEq)]
pub struct ResourceConfig {
    // LonasConfig::bindings と同じ値。register_shader の約束事の検査と shader_uniform_size に使う。違えば end_frame で panic
    pub bindings: BindingConfig,
    // LonasConfig::texture_atlas と同じ値。登録の時にアトラス上の場所を決め、満ちていれば Err にするために使う。違えば end_frame で panic
    pub texture_atlas: TextureAtlasConfig,
    #[cfg(feature = "text")]
    pub text: TextConfig,
}

impl ShaderId {
    pub(crate) fn index(self) -> u32 {
        self.0.index
    }
}

impl TextureId {
    // texture_rects の番号（§11 UV の変換）。0 は未指定のために予約し、1 から発行する
    pub(crate) fn slot(self) -> u32 {
        self.0.index
    }
}

// end_frame で GPU に反映する登録・解除
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum ResourceChange {
    ShaderAdded(ShaderId),
    ShaderRemoved(ShaderId),
    TextureAdded(TextureId),
    // 同じ大きさで中身を替えた（update_texture_*）。アトラス上の同じ場所に書き直す
    TextureUpdated(TextureId),
    TextureRemoved(TextureId),
}

struct ShaderEntry {
    source: String,
    module: naga::Module,
    reflection: ShaderReflection,
}

struct TextureEntry {
    // GPU へ転送するまでの画像。転送後は捨てる
    pending: Option<TextureData>,
    width: u32,
    height: u32,
    // 登録の時に決めたアトラス上の場所（§11 容量を超えた場合）
    placement: Placement,
    // 圧縮したままのテクスチャ（中身を替えられない）
    compressed: bool,
}

pub struct ResourceManager {
    id: u32,
    bindings: BindingConfig,
    texture_atlas: TextureAtlasConfig,
    // アトラスの詰め込み。GPU 側の Atlas はここで決めた場所に置く
    atlas_packer: ShelfPacker,
    shaders: Slots<ShaderEntry>,
    textures: Slots<TextureEntry>,
    #[cfg(feature = "text")]
    fonts: Slots<FontData>,
    #[cfg(feature = "text")]
    text_config: TextConfig,
    // 三角形化したグリフ（§13 ベクター）
    #[cfg(feature = "text")]
    vector_cache: VectorCache,
    // ラスタライズしたグリフと、グリフの番号（§13 グリフのアトラス）
    #[cfg(feature = "text")]
    bitmap_cache: BitmapCache,
    // 持ち続けるグリフの画素の合計の上限（バイト）。テストで小さくする
    #[cfg(feature = "text")]
    glyph_pixels_max_bytes: usize,
    // Sdf / Msdf の太らせる量を切り詰めた警告を出したか
    #[cfg(feature = "text")]
    warned_thickening: std::sync::atomic::AtomicBool,
    // ResourceManager のフレームの番号。end_frame で進める（§13 書き込み：write_text の細部）
    #[cfg(feature = "text")]
    text_frame: u64,
    // このフレームに write_text が作ったグリフの数（§13 グリフを作る負担を分ける）
    #[cfg(feature = "text")]
    new_glyphs: u32,
    changes: Vec<ResourceChange>,
}

impl ResourceManager {
    // 値が不正なら panic（§13 CPU 側の設定）
    pub fn new(config: ResourceConfig) -> Self {
        #[cfg(feature = "text")]
        config.text.validate();

        let id = NEXT_RESOURCE_MANAGER_ID.fetch_add(1, Ordering::Relaxed);
        // 番号 0（テクスチャ未指定）の場所は GPU 側の Atlas が置く
        let (atlas_packer, _) = ShelfPacker::for_texture_atlas(&config.texture_atlas);

        Self {
            id,
            bindings: config.bindings,
            texture_atlas: config.texture_atlas,
            atlas_packer,
            shaders: Slots::new(id, 0),
            // 番号 0 はテクスチャ未指定（ピンク紫の画素）のために予約する
            textures: Slots::new(id, 1),
            #[cfg(feature = "text")]
            fonts: Slots::new(id, 0),
            #[cfg(feature = "text")]
            text_config: config.text,
            #[cfg(feature = "text")]
            vector_cache: VectorCache::default(),
            #[cfg(feature = "text")]
            bitmap_cache: BitmapCache::default(),
            #[cfg(feature = "text")]
            glyph_pixels_max_bytes: crate::text::bitmap::PIXELS_MAX_BYTES,
            #[cfg(feature = "text")]
            warned_thickening: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "text")]
            text_frame: 0,
            #[cfg(feature = "text")]
            new_glyphs: 0,
            changes: Vec::new(),
        }
    }

    // WGSL を naga で検査する。誤りがあれば Err（位置を含むメッセージ）
    // Lonas の約束事（入口の関数・頂点の要素・描画先の色・つなぐ場所）に合わなくても Err（§11 シェーダーとの約束事）
    // Lonas の struct を使う場合は lonas::wgsl::STRUCTS を先頭につなげる（§11 シェーダーとの約束事）
    pub fn register_shader(&mut self, source: &str) -> Result<ShaderId, LonasError> {
        let checked = check_wgsl(source)?;

        check_conventions(&checked, &self.bindings)
            .map_err(|message| LonasError::InvalidShader { message: format!("Lonas の約束事に合いません: {message}") })?;

        let CheckedShader { module, reflection } = checked;
        let id = ShaderId(self.shaders.insert(ShaderEntry { source: source.to_owned(), module, reflection }));

        self.changes.push(ResourceChange::ShaderAdded(id));

        Ok(id)
    }

    // PNG / JPEG などの符号化済みの画像から登録する（§11 画像の形式）
    #[cfg(feature = "image")]
    // アトラスの 1 レイヤーに収まらなければ Err(TextureTooLarge)、アトラスが満ちていれば Err(TextureAtlasFull)（§11 容量を超えた場合）
    pub fn register_texture(&mut self, bytes: &[u8]) -> Result<TextureId, LonasError> {
        self.insert_texture(TextureData::decode(bytes)?)
    }

    // RGBA 各 8 ビットの生データから登録する。sRGB の値として扱う（§11 色）
    // 収まらない・満ちている時は register_texture と同じく Err
    pub fn register_texture_rgba(&mut self, width: u32, height: u32, bytes: &[u8]) -> Result<TextureId, LonasError> {
        self.insert_texture(TextureData::from_rgba(width, height, bytes.to_vec()))
    }

    // B, G, R, A の並びの生データから登録する（OS の動画の絵など）。並びは GPU で直すため、CPU で並べ替えなくてよい（§11 画像の形式）
    // 長さの扱い・Err は register_texture_rgba と同じ
    pub fn register_texture_bgra(&mut self, width: u32, height: u32, bytes: &[u8]) -> Result<TextureId, LonasError> {
        self.insert_texture(TextureData::from_bgra(width, height, bytes.to_vec()))
    }

    // 外の GPU の絵（GpuContext::import_external_image で作った ExternalFrame）から登録する。CPU を通さずに GPU 上で写す（§11 外の GPU の絵）
    // 収まらない・満ちている時は register_texture と同じく Err
    pub fn register_external_texture(&mut self, frame: ExternalFrame) -> Result<TextureId, LonasError> {
        self.insert_texture(TextureData::from_external(frame))
    }

    // ブロック圧縮（BC1・BC2・BC3・BC7）の絵を、解かずに GPU に置く（§11 圧縮したままのテクスチャ）。メモリは RGBA の 1/8（BC1）か 1/4
    // 使えるのは GpuContext::supports_compressed_textures が true の時だけ（false の GPU では、end_frame か flush_textures で panic）
    // いつも 1 枚ずつ置く。ミップマップは渡した段だけで、Lonas は作らない。中身は後から替えられない（update_* は Err）
    // sheet の大きさ・段の数・バイト列の長さが合わなければ panic（誤用）。大きすぎれば Err(TextureTooLarge)
    pub fn register_texture_compressed(&mut self, image: CompressedImage<'_>) -> Result<TextureId, LonasError> {
        let max = self.texture_atlas.separate.map_or(self.texture_atlas.size, |separate| separate.max_size);
        let (sheet_width, sheet_height) = (image.sheet_width, image.sheet_height);

        if sheet_width > max || sheet_height > max {
            return Err(LonasError::TextureTooLarge { width: sheet_width, height: sheet_height, max });
        }

        let data = TextureData::from_compressed(image);
        let placement = Placement::whole(data.width, data.height, sheet_width, sheet_height);

        Ok(self.add_texture_entry(data, placement))
    }

    // register_texture_rgba に、テクスチャごとの選び方を付けたもの（§11 ミップマップを作らないテクスチャ）
    // mipmaps が false なら、大きさによらず 1 枚ずつ置き、ミップマップを作らない（中身を替えた時も作り直さない）
    // TextureAtlasConfig::separate が None の時・1 枚ずつ置ける大きさを超える時は、選び方によらず register_texture_rgba と同じ
    pub fn register_texture_rgba_with(&mut self, width: u32, height: u32, bytes: &[u8], options: TextureOptions) -> Result<TextureId, LonasError> {
        self.insert_texture_with(TextureData::from_rgba(width, height, bytes.to_vec()), options)
    }

    // register_texture_bgra に、テクスチャごとの選び方を付けたもの。扱いは register_texture_rgba_with と同じ
    pub fn register_texture_bgra_with(&mut self, width: u32, height: u32, bytes: &[u8], options: TextureOptions) -> Result<TextureId, LonasError> {
        self.insert_texture_with(TextureData::from_bgra(width, height, bytes.to_vec()), options)
    }

    // register_external_texture に、テクスチャごとの選び方を付けたもの。扱いは register_texture_rgba_with と同じ
    pub fn register_external_texture_with(&mut self, frame: ExternalFrame, options: TextureOptions) -> Result<TextureId, LonasError> {
        self.insert_texture_with(TextureData::from_external(frame), options)
    }

    // 同じ大きさのまま中身だけを替える（RGBA 各 8 ビット、sRGB の値）。アトラス上の場所・TextureId は変わらない
    // バイト列の長さが登録した大きさ（幅 × 高さ × 4）と合わなければ Err で、何も変えない。反映は次の end_frame（§11 画像の形式）
    pub fn update_texture_rgba(&mut self, id: TextureId, bytes: &[u8]) -> Result<(), LonasError> {
        let (width, height) = self.replaced_size(id)?;
        Self::check_bytes(width, height, bytes)?;
        self.replace_texture(id, TextureData::from_rgba(width, height, bytes.to_vec()));

        Ok(())
    }

    // update_texture_rgba の BGRA 版。どの register_* で登録した TextureId でもよい
    pub fn update_texture_bgra(&mut self, id: TextureId, bytes: &[u8]) -> Result<(), LonasError> {
        let (width, height) = self.replaced_size(id)?;
        Self::check_bytes(width, height, bytes)?;
        self.replace_texture(id, TextureData::from_bgra(width, height, bytes.to_vec()));

        Ok(())
    }

    // 外の GPU の絵で中身を替える。絵の大きさが登録した大きさと違えば Err(ExternalTextureSizeMismatch) で、何も変えない
    // どの register_* で登録した TextureId でもよい。前に渡した絵は、ここで手放す（§11 外の GPU の絵）
    pub fn update_external_texture(&mut self, id: TextureId, frame: ExternalFrame) -> Result<(), LonasError> {
        let (width, height) = self.replaced_size(id)?;
        let (frame_width, frame_height) = frame.size();

        if (frame_width, frame_height) != (width, height) {
            return Err(LonasError::ExternalTextureSizeMismatch { width, height, frame_width, frame_height });
        }

        self.replace_texture(id, TextureData::from_external(frame));

        Ok(())
    }

    fn check_bytes(width: u32, height: u32, bytes: &[u8]) -> Result<(), LonasError> {
        if bytes.len() as u64 != width as u64 * height as u64 * 4 {
            return Err(LonasError::TextureSizeMismatch { width, height, len: bytes.len() });
        }

        Ok(())
    }

    // 中身を替える TextureId の大きさ。解除済みの ID・別の ResourceManager の ID は panic（誤用）
    // 圧縮したテクスチャは替えられないので Err（§11 圧縮したままのテクスチャ）
    fn replaced_size(&self, id: TextureId) -> Result<(u32, u32), LonasError> {
        self.check_owner(id.0, "TextureId");
        let entry = self.textures.get(id.0).expect("登録解除済みの TextureId の中身を替えようとしました");

        if entry.compressed {
            return Err(LonasError::CompressedTextureUpdate);
        }

        Ok((entry.width, entry.height))
    }

    fn replace_texture(&mut self, id: TextureId, data: TextureData) {
        self.textures.get_mut(id.0).expect("登録解除済みの TextureId です").pending = Some(data);

        // まだ GPU に置いていなければ、登録の時に新しい中身を置く。同じフレームに何度替えても書き直しは 1 回
        let pending = [ResourceChange::TextureAdded(id), ResourceChange::TextureUpdated(id)];

        if !self.changes.iter().any(|change| pending.contains(change)) {
            self.changes.push(ResourceChange::TextureUpdated(id));
        }
    }

    // 呼んだ時点で ID を無効にする。無効な ID を使う Object* は end_frame で panic（§11 登録解除）
    pub fn unregister_shader(&mut self, id: ShaderId) {
        self.check_owner(id.0, "ShaderId");
        self.shaders.remove(id.0).expect("登録解除済みの ShaderId を解除しました");

        // まだ GPU に反映していなければ、登録ごと取り消す
        if !remove_pending(&mut self.changes, ResourceChange::ShaderAdded(id)) {
            self.changes.push(ResourceChange::ShaderRemoved(id));
        }
    }

    pub fn unregister_texture(&mut self, id: TextureId) {
        self.check_owner(id.0, "TextureId");
        let entry = self.textures.remove(id.0).expect("登録解除済みの TextureId を解除しました");
        // 空いた場所は、この後の登録で使える。GPU 側の古い中身は end_frame で上書きされる
        self.atlas_packer.deallocate(entry.placement);
        remove_pending(&mut self.changes, ResourceChange::TextureUpdated(id));

        if !remove_pending(&mut self.changes, ResourceChange::TextureAdded(id)) {
            self.changes.push(ResourceChange::TextureRemoved(id));
        }
    }

    pub fn is_shader_valid(&self, id: ShaderId) -> bool {
        id.0.owner == self.id && self.shaders.get(id.0).is_some()
    }

    pub fn is_texture_valid(&self, id: TextureId) -> bool {
        id.0.owner == self.id && self.textures.get(id.0).is_some()
    }

    pub fn texture_size(&self, id: TextureId) -> (u32, u32) {
        let entry = self.texture_entry(id);

        (entry.width, entry.height)
    }

    // uniform の配列（BindingConfig::uniform の位置の var<storage, read> の配列）の要素の大きさ（バイト）。配列がなければ None
    // uniform() に渡す型の大きさを、描く前に確かめるために使う（end_frame では 4 バイトの倍数に切り上げて比べる、§11 uniform の型の検査）
    pub fn shader_uniform_size(&self, id: ShaderId) -> Option<u32> {
        self.shader_entry(id).reflection.uniform_size(&self.bindings)
    }

    // フラグメントシェーダーが lonas::wgsl::clip の lonas_clip_coverage を呼ぶか（§10 切り取り）
    // 呼ばないシェーダーでは、Object2D::clip_rounded・mask が効かない（clip_rect は効く）
    pub fn shader_uses_clip(&self, id: ShaderId) -> bool {
        self.shader_entry(id).reflection.uses_clip()
    }

    // そのシェーダーを、dimension の DrawManager*（VertexLayout は layout）の Object* に使えるかを調べる
    // 合わなければ Err（Object* に使うと end_frame で panic する）。register_shader では使い道が分からないため調べない所（§11 シェーダーとの約束事）
    pub fn shader_fits(&self, id: ShaderId, dimension: Dimension, layout: VertexLayout) -> Result<(), LonasError> {
        check_fits(&self.shader_entry(id).reflection, &self.bindings, dimension, layout)
            .map_err(|message| LonasError::IncompatibleShader { message })
    }

    // TrueType / OpenType のフォントを登録する。読めなければ Err（§13 フォントの登録）
    #[cfg(feature = "text")]
    // バイト列は ResourceManager が持つ。&[u8]・include_bytes! の値を渡すと、ここでヒープに写す
    // 写したくない時は register_font_static・register_font_shared を使う
    pub fn register_font(&mut self, bytes: impl Into<Vec<u8>>) -> Result<FontId, LonasError> {
        self.register_font_shared(std::sync::Arc::new(bytes.into()))
    }

    // register_font と同じ。プログラムに埋め込んだバイト列（include_bytes! の値など）を、写さずにそのまま使う（§13 フォントの登録）
    #[cfg(feature = "text")]
    pub fn register_font_static(&mut self, bytes: &'static [u8]) -> Result<FontId, LonasError> {
        self.register_font_shared(std::sync::Arc::new(bytes))
    }

    // register_font と同じ。使う側と分け合うバイト列（Arc<Vec<u8>>・メモリに写したファイルなど）を、写さずにそのまま使う（§13 フォントの登録）
    // 登録を解除し、その書体（register_font_variant で作ったものを含む）がすべて無くなると、Arc を手放す
    #[cfg(feature = "text")]
    pub fn register_font_shared(&mut self, bytes: std::sync::Arc<dyn AsRef<[u8]> + Send + Sync>) -> Result<FontId, LonasError> {
        let font = FontData::new(bytes).ok_or(LonasError::InvalidFont)?;

        Ok(FontId(self.fonts.insert(font)))
    }

    // 登録したフォントの、軸の位置だけを変えた書体を、別の FontId として登録する（§13 可変フォントの軸）。
    // バイト列は元と分け合う。元を登録解除しても、こちらは使える。軸の無いフォントでは元と同じ形になる
    #[cfg(feature = "text")]
    pub fn register_font_variant(&mut self, base: FontId, variations: &[FontVariation]) -> FontId {
        let font = self.font(base).variant(variations);

        FontId(self.fonts.insert(font))
    }

    // 可変フォントの軸。可変でなければ空（§13 可変フォントの軸）
    #[cfg(feature = "text")]
    pub fn font_axes(&self, id: FontId) -> Vec<FontAxis> {
        self.font(id).axes()
    }

    // 呼んだ時点で ID を無効にする。無効な ID を使う TextStyle は layout_text で panic
    #[cfg(feature = "text")]
    pub fn unregister_font(&mut self, id: FontId) {
        self.check_owner(id.0, "FontId");
        self.fonts.remove(id.0).expect("登録解除済みの FontId を解除しました");
        self.vector_cache.remove_font(id);
        self.bitmap_cache.remove_font(id);
    }

    #[cfg(feature = "text")]
    pub fn is_font_valid(&self, id: FontId) -> bool {
        id.0.owner == self.id && self.fonts.get(id.0).is_some()
    }

    #[cfg(feature = "text")]
    pub(crate) fn font(&self, id: FontId) -> &FontData {
        self.check_owner(id.0, "FontId");
        self.fonts.get(id.0).expect("登録解除済みの FontId です")
    }

    #[cfg(feature = "text")]
    pub(crate) fn text_config(&self) -> &TextConfig {
        &self.text_config
    }

    // キャッシュになければ三角形化して入れる。limited なら max_new_glyphs_per_frame を超えた分は作らず false
    #[cfg(feature = "text")]
    pub(crate) fn ensure_vector_shape(&mut self, key: ShapeKey, limited: bool) -> bool {
        if self.vector_cache.get(&key, self.text_frame).is_some() {
            return true;
        }

        if limited && self.text_config.max_new_glyphs_per_frame.is_some_and(|max| self.new_glyphs >= max) {
            return false;
        }

        let shape = tessellate_glyph(self.font(key.font), &key);
        self.vector_cache.insert(key, shape, self.text_frame);

        if limited {
            self.new_glyphs += 1;
        }

        true
    }

    // ensure_vector_shape の後に呼ぶ
    #[cfg(feature = "text")]
    pub(crate) fn vector_shape(&self, key: &ShapeKey) -> &GlyphShape {
        self.vector_cache.peek(key).expect("キャッシュにない形です")
    }

    #[cfg(feature = "text")]
    pub(crate) fn vector_cache(&self) -> &VectorCache {
        &self.vector_cache
    }

    // キャッシュになければラスタライズして入れる。limited なら max_new_glyphs_per_frame を超えた分は作らず false
    // ensure_vector_shape と同じ数を数える（上限は描き方によらず共通、§13 グリフを作る負担を分ける）
    #[cfg(feature = "text")]
    pub(crate) fn ensure_bitmap(&mut self, key: BitmapKey, limited: bool) -> bool {
        let distance = DistanceSettings { em_size: self.text_config.sdf_em_size, range: self.text_config.sdf_range };

        match self.bitmap_cache.touch(&key, self.text_frame) {
            Some(Touched::Ready) => return true,
            // 画素を捨てたグリフが、アトラスから追い出された後にまた使われた。同じ番号のまま画素を作り直す
            // 一度描いた字が消えないよう、max_new_glyphs_per_frame の数には入れない（§13 グリフの番号と、追い出した後）
            Some(Touched::NeedsPixels) => {
                let font = self.fonts.get(key.font.0).expect("登録解除済みの FontId です");
                self.bitmap_cache.restore_pixels(font, &key, distance);

                return true;
            }
            None => {}
        }

        if limited && self.text_config.max_new_glyphs_per_frame.is_some_and(|max| self.new_glyphs >= max) {
            return false;
        }

        let font = self.fonts.get(key.font.0).expect("登録解除済みの FontId です");
        self.bitmap_cache.insert(font, key, self.text_frame, distance);

        if limited {
            self.new_glyphs += 1;
        }

        true
    }

    // ensure_bitmap の後に呼ぶ
    #[cfg(feature = "text")]
    pub(crate) fn bitmap_glyph(&self, key: &BitmapKey) -> &BitmapGlyph {
        self.bitmap_cache.peek(key).expect("キャッシュにないグリフです")
    }

    #[cfg(feature = "text")]
    pub(crate) fn bitmap_cache_mut(&mut self) -> &mut BitmapCache {
        &mut self.bitmap_cache
    }

    // Sdf / Msdf で太らせる量（em）を、sdf_range で表せる量に切り詰める。切り詰めたら一度だけ警告する（§13 グリフの作り方）
    #[cfg(feature = "text")]
    pub(crate) fn clamp_thickening(&self, thickening: f32) -> f32 {
        let max = self.text_config.sdf_range / 2.0 / self.text_config.sdf_em_size as f32;

        if thickening > max {
            if !self.warned_thickening.swap(true, std::sync::atomic::Ordering::Relaxed) {
                log::warn!(
                    "Sdf / Msdf で太らせる量（{thickening} em）が sdf_range で表せる量（{max} em）を超えたため、切り詰めます。TextConfig::sdf_range を大きくしてください",
                );
            }
            return max;
        }

        thickening
    }

    // テストで、持ち続けるグリフの画素の上限を変える
    #[cfg(all(test, feature = "text"))]
    pub(crate) fn set_glyph_pixels_max_bytes(&mut self, max_bytes: usize) {
        self.glyph_pixels_max_bytes = max_bytes;
    }

    #[cfg(feature = "text")]
    pub(crate) fn text_frame(&self) -> u64 {
        self.text_frame
    }

    // end_frame の最後に呼ぶ。キャッシュの追い出し → 作った数を 0 に → フレームの番号を進める
    #[cfg(feature = "text")]
    pub(crate) fn finish_text_frame(&mut self) {
        self.vector_cache.evict(self.text_config.vector_cache_max_bytes, self.text_frame);
        // このフレームに置くグリフは、もうアトラスへ送ってある（apply_resource_changes）
        self.bitmap_cache.trim_pixels(self.glyph_pixels_max_bytes, self.text_frame);
        self.new_glyphs = 0;
        self.text_frame += 1;
    }

    // ---- end_frame（GpuContext）が使う ----

    pub(crate) fn bindings(&self) -> &BindingConfig {
        &self.bindings
    }

    pub(crate) fn owns_shader(&self, id: ShaderId) -> bool {
        id.0.owner == self.id
    }

    pub(crate) fn owns_texture(&self, id: TextureId) -> bool {
        id.0.owner == self.id
    }

    // GPU へまだ送っていない登録・更新・解除があるか
    pub(crate) fn has_changes(&self) -> bool {
        !self.changes.is_empty()
    }

    // そのテクスチャの、まだ GPU へ送っていない画像のバイト列を持っているか（テスト用）
    #[cfg(test)]
    pub(crate) fn holds_texture_data(&self, id: TextureId) -> bool {
        self.textures.get(id.0).is_some_and(|entry| entry.pending.is_some())
    }

    // 前回から溜まった登録・解除を、起きた順に取り出す
    pub(crate) fn take_changes(&mut self) -> Vec<ResourceChange> {
        std::mem::take(&mut self.changes)
    }

    pub(crate) fn shader_source(&self, id: ShaderId) -> &str {
        &self.shader_entry(id).source
    }

    pub(crate) fn shader_module(&self, id: ShaderId) -> &naga::Module {
        &self.shader_entry(id).module
    }

    pub(crate) fn shader_reflection(&self, id: ShaderId) -> &ShaderReflection {
        &self.shader_entry(id).reflection
    }

    // GPU へ転送する画像を受け取る。受け取った後、ResourceManager 側の画像は捨てる
    pub(crate) fn take_texture_data(&mut self, id: TextureId) -> Option<TextureData> {
        self.check_owner(id.0, "TextureId");
        self.textures.get_mut(id.0).expect("登録解除済みの TextureId です").pending.take()
    }

    fn insert_texture(&mut self, data: TextureData) -> Result<TextureId, LonasError> {
        self.insert_texture_with(data, TextureOptions { mipmaps: true })
    }

    fn insert_texture_with(&mut self, data: TextureData, options: TextureOptions) -> Result<TextureId, LonasError> {
        let (width, height) = (data.width, data.height);
        let placement = match self.place_without_mipmaps(width, height, options) {
            Some(placement) => placement,
            None => self.place_texture(width, height)?,
        };

        Ok(self.add_texture_entry(data, placement))
    }

    fn add_texture_entry(&mut self, data: TextureData, placement: Placement) -> TextureId {
        let (width, height) = (data.width, data.height);
        let id = TextureId(self.textures.insert(TextureEntry { compressed: matches!(data.contents, TextureContents::Compressed(_)), pending: Some(data), width, height, placement }));

        self.changes.push(ResourceChange::TextureAdded(id));

        id
    }

    // ミップマップを作らないテクスチャの場所。大きさによらず 1 枚ずつ置く（アトラスのレイヤーは、段数を絵ごとに変えられない）
    // 1 枚ずつ置けない時（separate が None・大きすぎる）は None で、いつもの置き方（ミップマップあり）に任せる
    fn place_without_mipmaps(&self, width: u32, height: u32, options: TextureOptions) -> Option<Placement> {
        let separate = self.texture_atlas.separate.filter(|_| !options.mipmaps)?;
        // 余白を足す前に比べ、桁あふれを防ぐ
        let placement = (width <= separate.max_size && height <= separate.max_size).then(|| self.atlas_packer.separate(width, height))?;

        (placement.outer_width <= separate.max_size && placement.outer_height <= separate.max_size).then_some(Placement { mipmaps: false, ..placement })
    }

    // アトラス上の場所を決める。入らなければ max_layers までレイヤーを足して探す（GPU のレイヤーは end_frame で足す）
    fn place_texture(&mut self, width: u32, height: u32) -> Result<Placement, LonasError> {
        let fits = self.atlas_packer.fits(width, height);

        // 大きいもの・1 レイヤーに収まらないものは 1 枚ずつ置く（§11 1 枚ずつ置くテクスチャ）
        if let Some(separate) = self.texture_atlas.separate
            && (!fits || width as u64 * height as u64 >= separate.min_pixels as u64)
        {
            // 余白を足す前に比べ、桁あふれを防ぐ
            if width <= separate.max_size && height <= separate.max_size {
                let placement = self.atlas_packer.separate(width, height);

                if placement.outer_width <= separate.max_size && placement.outer_height <= separate.max_size {
                    return Ok(placement);
                }
            }

            return Err(LonasError::TextureTooLarge { width, height, max: separate.max_size });
        }

        if !fits {
            return Err(LonasError::TextureTooLarge { width, height, max: self.texture_atlas.size });
        }

        loop {
            if let Some(placement) = self.atlas_packer.allocate(width, height) {
                return Ok(placement);
            }

            if self.atlas_packer.layer_count() >= self.texture_atlas.max_layers {
                return Err(LonasError::TextureAtlasFull { width, height });
            }

            self.atlas_packer.add_layers(1);
        }
    }

    pub(crate) fn texture_placement(&self, id: TextureId) -> Placement {
        self.texture_entry(id).placement
    }

    pub(crate) fn texture_atlas_config(&self) -> &TextureAtlasConfig {
        &self.texture_atlas
    }

    fn shader_entry(&self, id: ShaderId) -> &ShaderEntry {
        self.check_owner(id.0, "ShaderId");
        self.shaders.get(id.0).expect("登録解除済みの ShaderId です")
    }

    fn texture_entry(&self, id: TextureId) -> &TextureEntry {
        self.check_owner(id.0, "TextureId");
        self.textures.get(id.0).expect("登録解除済みの TextureId です")
    }

    fn check_owner(&self, id: SlotId, name: &str) {
        assert_eq!(id.owner, self.id, "別の ResourceManager の {name} です");
    }
}

fn remove_pending(changes: &mut Vec<ResourceChange>, change: ResourceChange) -> bool {
    match changes.iter().position(|&pending| pending == change) {
        Some(index) => {
            changes.remove(index);
            true
        }
        None => false,
    }
}

#[cfg(test)]
impl ResourceConfig {
    // テスト用の設定
    pub(crate) fn for_tests() -> Self {
        Self {
            bindings: crate::config::tests::sample_config().bindings,
            texture_atlas: crate::config::tests::sample_config().texture_atlas,
            #[cfg(feature = "text")]
            text: TextConfig {
                sdf_em_size: 48,
                sdf_range: 8.0,
                max_new_glyphs_per_frame: Some(64),
                vector_cache_max_bytes: 64 << 20,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wgsl::STRUCTS;

    const VALID: &str = "@vertex fn vs() -> @builtin(position) vec4<f32> { return vec4(0.0); }
        @fragment fn fs() -> @location(0) vec4<f32> { return vec4(1.0); }";

    // sample_config の BindingConfig（camera 0/0・instances 0/1・instance_order 0/2・atlas 1/0〜1/2・uniform 2/0）に合うシェーダー
    const BINDINGS: &str = "
        @group(0) @binding(0) var<uniform> camera: Camera;
        @group(0) @binding(1) var<storage, read> instances: array<Instance2D>;
        @group(0) @binding(2) var<storage, read> instance_order: array<u32>;
        @group(1) @binding(0) var atlas: texture_2d_array<f32>;
        @group(1) @binding(1) var atlas_sampler: sampler;
        @group(1) @binding(2) var<storage, read> texture_rects: array<TextureRect>;
        struct Wave { time: f32, offset: vec3<f32> }
        @group(2) @binding(0) var<storage, read> uniforms: array<Wave>;
        struct Out { @builtin(position) clip: vec4<f32>, @location(0) uv: vec2<f32> }
    ";
    const SPRITE: &str = "
        @vertex fn vs(@location(0) position: vec3<f32>, @location(2) uv: vec2<f32>, @builtin(instance_index) i: u32) -> Out {
            let inst = instances[instance_order[i]];
            let wave = uniforms[inst.uniform_index];
            return Out(camera.view_projection * vec4(position.xy + inst.position + wave.offset.xy, 0.0, 1.0), uv);
        }
        @fragment fn fs(input: Out) -> @location(0) vec4<f32> {
            let rect = texture_rects[1];
            return textureSample(atlas, atlas_sampler, rect.rect.xy + input.uv * rect.rect.zw, rect.layer);
        }
    ";

    fn sprite() -> String {
        format!("{STRUCTS}{BINDINGS}{SPRITE}")
    }

    fn register_error(source: &str) -> String {
        let source = format!("{STRUCTS}{BINDINGS}{source}");

        match ResourceManager::new(ResourceConfig::for_tests()).register_shader(&source) {
            Ok(_) => panic!("Err になりませんでした:\n{source}"),
            Err(error) => error.to_string(),
        }
    }

    fn pixels(width: u32, height: u32) -> Vec<u8> {
        vec![255; (width * height * 4) as usize]
    }

    // ミップマップを作らないテクスチャは、小さくても 1 枚ずつ置く。置けない時は、いつもの置き方（ミップマップあり）
    #[test]
    fn textures_without_mipmaps_are_placed_separately() {
        let without = TextureOptions { mipmaps: false };
        let mut config = ResourceConfig::for_tests();
        config.texture_atlas.size = 64;
        config.texture_atlas.separate = Some(crate::config::SeparateTextureConfig { min_pixels: 400, max_size: 200 });
        let mut resources = ResourceManager::new(config.clone());
        let mut place = |width, height, options| {
            resources.register_texture_rgba_with(width, height, &pixels(width, height), options).map(|id| resources.texture_placement(id)).map(|at| (at.separate, at.mipmaps))
        };

        assert_eq!(place(10, 10, without).unwrap(), (true, false));
        assert_eq!(place(10, 10, TextureOptions { mipmaps: true }).unwrap(), (false, true));
        assert_eq!(place(60, 60, TextureOptions { mipmaps: true }).unwrap(), (true, true));
        // 1 枚ずつ置ける大きさを超える：選び方によらず、いつもと同じ Err
        assert!(matches!(place(1, 5000, without), Err(LonasError::TextureTooLarge { max: 200, .. })));

        // separate が無い設定では、アトラスに詰めてミップマップを作る
        config.texture_atlas.separate = None;
        let mut resources = ResourceManager::new(config);
        let id = resources.register_texture_bgra_with(10, 10, &pixels(10, 10), without).unwrap();
        assert_eq!((resources.texture_placement(id).separate, resources.texture_placement(id).mipmaps), (false, true));
    }

    // 1 枚ずつ置くテクスチャは、アトラスのレイヤーを使わない。max_size を超えたら Err
    #[test]
    fn separate_textures_do_not_use_layers() {
        let mut config = ResourceConfig::for_tests();
        config.texture_atlas.size = 64;
        config.texture_atlas.max_layers = 1;
        config.texture_atlas.separate = Some(crate::config::SeparateTextureConfig { min_pixels: 400, max_size: 200 });
        let mut resources = ResourceManager::new(config);
        let mut register = |width, height| resources.register_texture_rgba(width, height, &pixels(width, height)).map(|id| (id, resources.texture_placement(id).separate));

        assert!(!register(10, 10).unwrap().1);
        // 画素は少ないが、1 レイヤーに収まらない
        assert!(register(100, 2).unwrap().1);
        let big: Vec<_> = (0..5).map(|_| register(60, 60).unwrap()).collect();
        assert!(big.iter().all(|&(_, separate)| separate));
        // 余白を含めて 200 を超える
        assert!(matches!(register(200, 4), Err(LonasError::TextureTooLarge { width: 200, height: 4, max: 200 })));
        assert!(matches!(register(1, 5000), Err(LonasError::TextureTooLarge { max: 200, .. })));
        assert!(!register(10, 10).unwrap().1);

        for (id, _) in big {
            resources.unregister_texture(id);
        }
        assert_eq!(resources.atlas_packer.layer_count(), 1);
    }

    #[test]
    fn registers_valid_shader_and_rejects_invalid() {
        let mut resources = ResourceManager::new(ResourceConfig::for_tests());

        assert!(resources.register_shader("fn main( {").is_err());

        let source = format!("{STRUCTS}{VALID}");
        let id = resources.register_shader(&source).unwrap();
        assert!(resources.is_shader_valid(id));
        assert_eq!(resources.shader_source(id), source);
        assert_eq!(resources.take_changes(), vec![ResourceChange::ShaderAdded(id)]);
    }

    #[test]
    fn texture_slots_start_at_one() {
        let mut resources = ResourceManager::new(ResourceConfig::for_tests());
        let id = resources.register_texture_rgba(2, 2, &pixels(2, 2)).unwrap();

        assert_eq!(id.slot(), 1);
        assert_eq!(resources.texture_size(id), (2, 2));
    }

    #[test]
    #[should_panic(expected = "画像の大きさとバイト列の長さが合いません")]
    fn rgba_length_mismatch_panics() {
        ResourceManager::new(ResourceConfig::for_tests()).register_texture_rgba(2, 2, &[0; 15]).unwrap();
    }

    #[test]
    fn unregister_invalidates_and_reuses_slot_with_new_generation() {
        let mut resources = ResourceManager::new(ResourceConfig::for_tests());
        let old = resources.register_texture_rgba(1, 1, &pixels(1, 1)).unwrap();
        resources.take_changes();

        resources.unregister_texture(old);
        assert!(!resources.is_texture_valid(old));

        let new = resources.register_texture_rgba(1, 1, &pixels(1, 1)).unwrap();
        // 番号は再利用されるが、世代で古い ID と区別できる
        assert_eq!(new.slot(), old.slot());
        assert_ne!(new, old);
        assert!(!resources.is_texture_valid(old));
        assert!(resources.is_texture_valid(new));
        assert_eq!(
            resources.take_changes(),
            vec![ResourceChange::TextureRemoved(old), ResourceChange::TextureAdded(new)],
        );
    }

    #[test]
    fn unregister_before_end_frame_cancels_registration() {
        let mut resources = ResourceManager::new(ResourceConfig::for_tests());
        let id = resources.register_shader(VALID).unwrap();

        resources.unregister_shader(id);
        // GPU に反映する前に取り消したため、何も反映しない
        assert!(resources.take_changes().is_empty());
    }

    #[test]
    #[should_panic(expected = "登録解除済みの ShaderId を解除しました")]
    fn double_unregister_panics() {
        let mut resources = ResourceManager::new(ResourceConfig::for_tests());
        let id = resources.register_shader(VALID).unwrap();

        resources.unregister_shader(id);
        resources.unregister_shader(id);
    }

    #[test]
    fn ids_from_other_manager_are_distinguished() {
        let mut a = ResourceManager::new(ResourceConfig::for_tests());
        let b = ResourceManager::new(ResourceConfig::for_tests());
        let id = a.register_shader(VALID).unwrap();

        assert!(a.owns_shader(id));
        assert!(!b.owns_shader(id));
        assert!(!b.is_shader_valid(id));
    }

    #[test]
    fn texture_data_is_taken_once() {
        let mut resources = ResourceManager::new(ResourceConfig::for_tests());
        let id = resources.register_texture_rgba(1, 1, &pixels(1, 1)).unwrap();

        assert!(resources.take_texture_data(id).is_some());
        // 転送した後は捨てられている
        assert!(resources.take_texture_data(id).is_none());
        assert_eq!(resources.texture_size(id), (1, 1));
    }

    #[cfg(feature = "image")]
    #[test]
    fn decodes_png() {
        // 1×1 の赤い画素の PNG を作って読み込む
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(1, 1, image::Rgba([255, 0, 0, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();

        let mut resources = ResourceManager::new(ResourceConfig::for_tests());
        let id = resources.register_texture(&png).unwrap();

        assert_eq!(resources.take_texture_data(id).unwrap().pixels(), vec![255, 0, 0, 255]);
        assert!(resources.register_texture(&[1, 2, 3]).is_err());
    }

    // ---- §11 シェーダーとの約束事：register_shader で調べる所 ----

    #[test]
    fn conforming_shader_is_registered() {
        let mut resources = ResourceManager::new(ResourceConfig::for_tests());

        assert!(resources.register_shader(&sprite()).is_ok());
        // 使わない宣言は BindingConfig にない場所でもよい（wgpu も見ない）
        let unused = format!("{}@group(5) @binding(9) var<storage, read> spare: array<u32>;", sprite());
        assert!(resources.register_shader(&unused).is_ok());
        // compute の入口があってもよい
        let compute = format!("{}@compute @workgroup_size(1) fn cs() {{}}", sprite());
        assert!(resources.register_shader(&compute).is_ok());
    }

    #[test]
    fn entry_points_must_be_one_vertex_and_one_fragment() {
        let fs = "@fragment fn fs() -> @location(0) vec4<f32> { return vec4(1.0); }";
        let vs = "@vertex fn vs() -> @builtin(position) vec4<f32> { return vec4(0.0); }";

        assert!(register_error(vs).contains("@fragment の入口の関数がありません"));
        assert!(register_error(fs).contains("@vertex の入口の関数がありません"));

        let two = format!("{vs}{fs}@vertex fn vs2() -> @builtin(position) vec4<f32> {{ return vec4(0.0); }}");
        assert!(register_error(&two).contains("@vertex の入口の関数が 2 つ以上"));
    }

    #[test]
    fn vertex_inputs_follow_the_fixed_locations() {
        let fs = "@fragment fn fs() -> @location(0) vec4<f32> { return vec4(1.0); }";

        let location = format!("@vertex fn vs(@location(4) extra: vec4<f32>) -> @builtin(position) vec4<f32> {{ return extra; }}{fs}");
        assert!(register_error(&location).contains("@location(4) は使えません"));

        let integer = format!("@vertex fn vs(@location(1) color: vec4<u32>) -> @builtin(position) vec4<f32> {{ return vec4<f32>(color); }}{fs}");
        assert!(register_error(&integer).contains("@location(1) は f32"));
    }

    #[test]
    fn fragment_must_write_color_and_read_vertex_outputs() {
        let vs = "@vertex fn vs() -> Out { return Out(vec4(0.0), vec2(0.0)); }";

        let no_color = format!("{vs}@fragment fn fs() -> @location(1) vec4<f32> {{ return vec4(1.0); }}");
        assert!(register_error(&no_color).contains("@location(0)（描画先の色）を書いていません"));

        let integer = format!("{vs}@fragment fn fs() -> @location(0) vec4<u32> {{ return vec4(1u); }}");
        assert!(register_error(&integer).contains("@location(0) は f32"));

        let missing = format!("{vs}@fragment fn fs(@location(3) x: vec4<f32>) -> @location(0) vec4<f32> {{ return x; }}");
        assert!(register_error(&missing).contains("@location(3) が、頂点シェーダーの出力と合いません"));

        let other_type = format!("{vs}@fragment fn fs(@location(0) uv: vec3<f32>) -> @location(0) vec4<f32> {{ return vec4(uv, 1.0); }}");
        assert!(register_error(&other_type).contains("@location(0) が、頂点シェーダーの出力と合いません"));
    }

    #[test]
    fn bindings_must_match_the_binding_config() {
        let shader = |declaration: &str, body: &str| {
            format!(
                "{declaration}
                @vertex fn vs() -> @builtin(position) vec4<f32> {{ {body} return vec4(0.0); }}
                @fragment fn fs() -> @location(0) vec4<f32> {{ return vec4(1.0); }}"
            )
        };
        // BINDINGS と別の名前で宣言するため、STRUCTS だけをつなげて登録する
        let error = |source: String| {
            let source = format!("{STRUCTS}{source}");
            ResourceManager::new(ResourceConfig::for_tests()).register_shader(&source).unwrap_err().to_string()
        };

        let unknown = shader("@group(4) @binding(0) var<storage, read> extra: array<u32>;", "_ = extra[0];");
        assert!(error(unknown).contains("group 4, binding 0 は BindingConfig のどの場所でもありません"));

        let camera = shader("@group(0) @binding(0) var<uniform> camera: vec4<f32>;", "_ = camera;");
        assert!(error(camera).contains("camera（group 0, binding 0）"));

        let instances = shader("@group(0) @binding(1) var<storage, read> instances: array<vec4<f32>>;", "_ = instances[0];");
        assert!(error(instances).contains("instances（group 0, binding 1）"));

        let writable = shader("@group(0) @binding(2) var<storage, read_write> order: array<u32>;", "_ = order[0];");
        assert!(error(writable).contains("instance_order（group 0, binding 2）"));

        let texture = shader("@group(1) @binding(0) var atlas: texture_2d<f32>;", "_ = atlas;");
        assert!(error(texture).contains("atlas_texture（group 1, binding 0）は texture_2d_array<f32>"));

        let sampler = shader("@group(1) @binding(1) var atlas_sampler: sampler_comparison;", "_ = atlas_sampler;");
        assert!(error(sampler).contains("atlas_sampler（group 1, binding 1）は sampler"));

        let uniform = shader("struct U { a: f32 } @group(2) @binding(0) var<storage, read> u: U;", "_ = u.a;");
        assert!(error(uniform).contains("uniform（group 2, binding 0）は var<storage, read> の配列"));

        // 3D の Instance3D も登録はできる（2D / 3D は shader_fits で調べる）
        let instances_3d = shader("@group(0) @binding(1) var<storage, read> instances: array<Instance3D>;", "_ = instances[0];");
        assert!(ResourceManager::new(ResourceConfig::for_tests()).register_shader(&format!("{STRUCTS}{instances_3d}")).is_ok());
    }

    #[test]
    fn text_shaders_follow_the_conventions() {
        #[cfg(feature = "text")]
        {
            use crate::text::{GlyphMethod, Hinting};

            let config = ResourceConfig::for_tests();
            let mut resources = ResourceManager::new(config.clone());

            #[allow(unused_mut)]
            let mut methods = vec![GlyphMethod::Vector, GlyphMethod::Bitmap { hinting: Hinting::Light }];
            #[cfg(feature = "msdf")]
            methods.extend([GlyphMethod::Sdf, GlyphMethod::Msdf]);

            // 文字は PositionColorUvNormal の DrawManager* に書く（§13 書き込み）
            for method in methods {
                for dimension in [Dimension::D2, Dimension::D3] {
                    let id = resources.register_shader(&crate::wgsl::text_shader(&config.bindings, method, dimension)).unwrap();
                    assert!(resources.shader_fits(id, dimension, VertexLayout::PositionColorUvNormal).is_ok());
                }
            }
        }
    }

    #[test]
    fn shader_fits_checks_dimension_and_vertex_layout() {
        let mut resources = ResourceManager::new(ResourceConfig::for_tests());
        let id = resources.register_shader(&sprite()).unwrap();

        assert!(resources.shader_fits(id, Dimension::D2, VertexLayout::PositionColorUv).is_ok());
        assert!(resources.shader_fits(id, Dimension::D2, VertexLayout::PositionColorUvNormal).is_ok());

        let error = resources.shader_fits(id, Dimension::D3, VertexLayout::PositionColorUv).unwrap_err().to_string();
        assert!(error.contains("instances の要素が 48 バイト"), "{error}");

        let error = resources.shader_fits(id, Dimension::D2, VertexLayout::PositionColor).unwrap_err().to_string();
        assert!(error.contains("@location(2)"), "{error}");

        // instances を使わないシェーダーは 2D でも 3D でも使える
        let plain = resources.register_shader(VALID).unwrap();
        assert!(resources.shader_fits(plain, Dimension::D3, VertexLayout::Position).is_ok());
    }

    #[test]
    fn shader_uniform_size_is_the_array_element() {
        let mut resources = ResourceManager::new(ResourceConfig::for_tests());
        let with_uniform = resources.register_shader(&sprite()).unwrap();
        let without = resources.register_shader(VALID).unwrap();

        // f32 と vec3<f32>：vec3 の境界（16 バイト）に合わせて 32 バイト
        assert_eq!(resources.shader_uniform_size(with_uniform), Some(32));
        assert_eq!(resources.shader_uniform_size(without), None);
    }

    // ---- update_texture_rgba ----

    #[test]
    fn update_texture_replaces_contents_of_the_same_size() {
        let mut resources = ResourceManager::new(ResourceConfig::for_tests());
        let id = resources.register_texture_rgba(1, 2, &[1; 8]).unwrap();

        // GPU に置く前に替えれば、登録の時に新しい中身を置く
        resources.update_texture_rgba(id, &[2; 8]).unwrap();
        assert_eq!(resources.take_changes(), vec![ResourceChange::TextureAdded(id)]);
        assert_eq!(resources.take_texture_data(id).unwrap().pixels(), vec![2; 8]);

        // 置いた後は書き直しを 1 回だけ積む。最後に渡した中身を使う
        resources.update_texture_rgba(id, &[3; 8]).unwrap();
        resources.update_texture_rgba(id, &[4; 8]).unwrap();
        assert_eq!(resources.take_changes(), vec![ResourceChange::TextureUpdated(id)]);
        assert_eq!(resources.take_texture_data(id).unwrap().pixels(), vec![4; 8]);
        assert_eq!(resources.texture_size(id), (1, 2));
    }

    #[test]
    fn update_texture_with_wrong_length_is_err_and_changes_nothing() {
        let mut resources = ResourceManager::new(ResourceConfig::for_tests());
        let id = resources.register_texture_rgba(2, 2, &pixels(2, 2)).unwrap();
        resources.take_changes();
        resources.take_texture_data(id);

        let error = resources.update_texture_rgba(id, &[0; 12]).unwrap_err();
        assert!(matches!(error, LonasError::TextureSizeMismatch { width: 2, height: 2, len: 12 }));
        assert!(resources.take_changes().is_empty());
        assert!(resources.take_texture_data(id).is_none());
    }

    #[test]
    fn unregister_drops_pending_update() {
        let mut resources = ResourceManager::new(ResourceConfig::for_tests());
        let id = resources.register_texture_rgba(1, 1, &pixels(1, 1)).unwrap();
        resources.take_changes();

        resources.update_texture_rgba(id, &pixels(1, 1)).unwrap();
        resources.unregister_texture(id);
        assert_eq!(resources.take_changes(), vec![ResourceChange::TextureRemoved(id)]);
    }

    // ---- BGRA（§11 画像の形式）----

    #[test]
    fn bgra_is_kept_as_bgra_and_can_replace_rgba() {
        let mut resources = ResourceManager::new(ResourceConfig::for_tests());
        let id = resources.register_texture_bgra(1, 2, &[1; 8]).unwrap();
        assert_eq!(resources.texture_size(id), (1, 2));
        assert!(matches!(resources.take_texture_data(id).unwrap().contents, TextureContents::Bgra(_)));
        resources.take_changes();

        // どの register_* で登録した ID も、どの update_texture_* でも替えられる
        resources.update_texture_bgra(id, &[2; 8]).unwrap();
        resources.update_texture_rgba(id, &[3; 8]).unwrap();
        assert_eq!(resources.take_changes(), vec![ResourceChange::TextureUpdated(id)]);
        let data = resources.take_texture_data(id).unwrap();
        assert!(matches!(data.contents, TextureContents::Rgba(_)));
        assert_eq!(data.pixels(), vec![3; 8]);

        let error = resources.update_texture_bgra(id, &[0; 4]).unwrap_err();
        assert!(matches!(error, LonasError::TextureSizeMismatch { width: 1, height: 2, len: 4 }));
    }

    #[test]
    #[should_panic(expected = "BGRA には 16 バイト必要")]
    fn bgra_length_mismatch_panics() {
        ResourceManager::new(ResourceConfig::for_tests()).register_texture_bgra(2, 2, &[0; 15]).unwrap();
    }

    #[test]
    #[should_panic(expected = "登録解除済みの TextureId の中身を替えようとしました")]
    fn update_unregistered_bgra_texture_panics() {
        let mut resources = ResourceManager::new(ResourceConfig::for_tests());
        let id = resources.register_texture_bgra(1, 1, &pixels(1, 1)).unwrap();
        resources.unregister_texture(id);
        let _ = resources.update_texture_bgra(id, &pixels(1, 1));
    }

    #[test]
    #[should_panic(expected = "登録解除済みの TextureId の中身を替えようとしました")]
    fn update_unregistered_texture_panics() {
        let mut resources = ResourceManager::new(ResourceConfig::for_tests());
        let id = resources.register_texture_rgba(1, 1, &pixels(1, 1)).unwrap();

        resources.unregister_texture(id);
        let _ = resources.update_texture_rgba(id, &pixels(1, 1));
    }
}
