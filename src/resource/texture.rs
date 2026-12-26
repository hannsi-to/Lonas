// 登録した画像（§11 画像の形式）。色は sRGB の値
// 中身は RGBA・BGRA の生データか、外の GPU の絵（§11 外の GPU の絵）

use crate::gpu::ExternalFrame;

#[derive(Debug)]
pub(crate) struct TextureData {
    pub width: u32,
    pub height: u32,
    pub contents: TextureContents,
}

// GPU へ置く中身。RGBA はアトラスへそのまま転送し、BGRA と外の絵は GPU の描画で並びを直して写す
#[derive(Debug)]
pub(crate) enum TextureContents {
    Rgba(Vec<u8>),
    Bgra(Vec<u8>),
    External(ExternalFrame),
    Compressed(CompressedData),
}

// ブロック圧縮の形式（§11 圧縮したままのテクスチャ）。どれも 4×4 画素の箱ごとで、色は sRGB の値
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum CompressedFormat {
    /// DXT1。箱 1 つ 8 バイト
    Bc1,
    /// DXT3。箱 1 つ 16 バイト
    Bc2,
    /// DXT5。箱 1 つ 16 バイト
    Bc3,
    /// 箱 1 つ 16 バイト
    Bc7,
}

impl CompressedFormat {
    /// 箱（4×4 画素）1 つのバイト数
    pub fn block_bytes(self) -> u32 {
        match self {
            Self::Bc1 => 8,
            Self::Bc2 | Self::Bc3 | Self::Bc7 => 16,
        }
    }

    /// sheet_width × sheet_height の絵の、level 段目のバイト数
    pub fn level_bytes(self, sheet_width: u32, sheet_height: u32, level: u32) -> u64 {
        let boxes = |side: u32| (side >> level).max(1).div_ceil(4) as u64;

        boxes(sheet_width) * boxes(sheet_height) * self.block_bytes() as u64
    }

    pub(crate) fn wgpu(self) -> wgpu::TextureFormat {
        match self {
            Self::Bc1 => wgpu::TextureFormat::Bc1RgbaUnormSrgb,
            Self::Bc2 => wgpu::TextureFormat::Bc2RgbaUnormSrgb,
            Self::Bc3 => wgpu::TextureFormat::Bc3RgbaUnormSrgb,
            Self::Bc7 => wgpu::TextureFormat::Bc7RgbaUnormSrgb,
        }
    }
}

// register_texture_compressed に渡す絵（§11 圧縮したままのテクスチャ）
#[derive(Copy, Clone, Debug)]
pub struct CompressedImage<'a> {
    pub format: CompressedFormat,
    /// 見せる大きさ（画素）。sheet の左上から取る
    pub width: u32,
    pub height: u32,
    /// 箱の並びの大きさ（画素）。4 の倍数で、width・height 以上
    pub sheet_width: u32,
    pub sheet_height: u32,
    /// 大きい順のミップマップ。初めの段が sheet の大きさで、段ごとに半分。渡した段だけを使う（Lonas は作らない）
    pub levels: &'a [&'a [u8]],
}

#[derive(Debug)]
pub(crate) struct CompressedData {
    pub format: CompressedFormat,
    pub sheet: (u32, u32),
    pub levels: Vec<Vec<u8>>,
}

impl TextureData {
    // 大きさ・段の数・バイト列の長さが合わなければ panic（誤用）
    pub(crate) fn from_compressed(image: CompressedImage<'_>) -> Self {
        let CompressedImage { format, width, height, sheet_width, sheet_height, levels } = image;

        assert!(width > 0 && height > 0, "大きさ 0 の画像は登録できません");
        assert!(
            sheet_width.is_multiple_of(4) && sheet_height.is_multiple_of(4) && width <= sheet_width && height <= sheet_height,
            "圧縮した画像の箱の並び（{sheet_width}×{sheet_height}）は、4 の倍数で、見せる大きさ（{width}×{height}）以上にしてください",
        );
        assert!(
            !levels.is_empty() && levels.len() as u32 <= sheet_width.max(sheet_height).ilog2() + 1,
            "{sheet_width}×{sheet_height} の画像に {} 段のミップマップは渡せません",
            levels.len(),
        );

        for (level, bytes) in levels.iter().enumerate() {
            let needed = format.level_bytes(sheet_width, sheet_height, level as u32);

            assert_eq!(bytes.len() as u64, needed, "圧縮した画像の {level} 段目のバイト列の長さが合いません（{sheet_width}×{sheet_height} の {format:?}）");
        }

        let levels = levels.iter().map(|bytes| bytes.to_vec()).collect();

        Self { width, height, contents: TextureContents::Compressed(CompressedData { format, sheet: (sheet_width, sheet_height), levels }) }
    }

    // 大きさとバイト列の長さが合わなければ panic（誤用）
    pub(crate) fn from_rgba(width: u32, height: u32, pixels: Vec<u8>) -> Self {
        check_len(width, height, &pixels, "RGBA");

        Self { width, height, contents: TextureContents::Rgba(pixels) }
    }

    // 並びが B, G, R, A の生データ。長さの扱いは from_rgba と同じ
    pub(crate) fn from_bgra(width: u32, height: u32, pixels: Vec<u8>) -> Self {
        check_len(width, height, &pixels, "BGRA");

        Self { width, height, contents: TextureContents::Bgra(pixels) }
    }

    pub(crate) fn from_external(frame: ExternalFrame) -> Self {
        let (width, height) = frame.size();

        Self { width, height, contents: TextureContents::External(frame) }
    }

    // テスト用：生データ（RGBA / BGRA）の中身
    #[cfg(test)]
    pub(crate) fn pixels(&self) -> &[u8] {
        match &self.contents {
            TextureContents::Rgba(pixels) | TextureContents::Bgra(pixels) => pixels,
            TextureContents::Compressed(_) => panic!("圧縮した絵には生データがありません"),
            TextureContents::External(_) => panic!("外の絵には生データがありません"),
        }
    }

    #[cfg(feature = "image")]
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self, image::ImageError> {
        let image = image::load_from_memory(bytes)?.into_rgba8();
        let (width, height) = image.dimensions();

        Ok(Self::from_rgba(width, height, image.into_raw()))
    }
}

fn check_len(width: u32, height: u32, pixels: &[u8], order: &str) {
    assert!(width > 0 && height > 0, "大きさ 0 の画像は登録できません");
    assert_eq!(
        pixels.len() as u64,
        width as u64 * height as u64 * 4,
        "画像の大きさとバイト列の長さが合いません（{width}×{height} の {order} には {} バイト必要）",
        width as u64 * height as u64 * 4,
    );
}
