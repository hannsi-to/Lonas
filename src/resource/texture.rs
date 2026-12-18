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
}

impl TextureData {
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
