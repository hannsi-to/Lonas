// 環境に起因するエラーと、登録時の入力のエラー（§11 エラーの方針）。誤用は panic

use std::fmt;

use crate::config::{AlphaMode, PresentMode};

#[non_exhaustive]
#[derive(Debug)]
pub enum LonasError {
    // ---- 環境 ----
    // 指定したバックエンドのアダプターがない（§8）
    AdapterNotFound(wgpu::RequestAdapterError),
    // 必須の機能がない（§8・§11 環境の判定）
    UnsupportedAdapter { missing: &'static str },
    RequestDevice(wgpu::RequestDeviceError),
    CreateSurface(wgpu::CreateSurfaceError),
    DeviceLost { reason: String },
    // sRGB のフォーマットに対応していない（§11 サーフェスのフォーマット）
    UnsupportedSurfaceFormat,
    UnsupportedSampleCount { requested: u32, supported: Vec<u32> },
    UnsupportedPresentMode(PresentMode),
    UnsupportedAlphaMode(AlphaMode),
    // アトラスの大きさ・レイヤー数・バインドグループの数などがアダプターの上限を超えている
    LimitExceeded { limit: &'static str, requested: u64, max: u64 },
    // 外の GPU の絵を、このバックエンド・この絵の形では使えない（§11 外の GPU の絵）。使う側は CPU の道（register_texture_bgra など）に戻る
    UnsupportedExternalImage { reason: String },

    // ---- 登録時の入力（§11 ResourceManager）----
    // naga の検査結果。message はエラーの位置を含む
    InvalidShader { message: String },
    // 2D / 3D・VertexLayout に合わない（ResourceManager::shader_fits、§11 シェーダーとの約束事）
    IncompatibleShader { message: String },
    // update_texture_rgba のバイト列の長さが、登録した大きさ（幅 × 高さ × 4）と違う
    TextureSizeMismatch { width: u32, height: u32, len: usize },
    // update_external_texture の絵の大きさが、登録した大きさと違う
    ExternalTextureSizeMismatch { width: u32, height: u32, frame_width: u32, frame_height: u32 },
    // 圧縮したテクスチャ（register_texture_compressed）の中身は替えられない（§11 圧縮したままのテクスチャ）
    CompressedTextureUpdate,
    // 画像が余白を含めてアトラスの 1 レイヤー（size × size）に収まらない（§11 容量を超えた場合）
    TextureTooLarge { width: u32, height: u32, max: u32 },
    // アトラスが max_layers まで満ちていて、画像を置く場所がない（§11 容量を超えた場合）
    TextureAtlasFull { width: u32, height: u32 },
    #[cfg(feature = "image")]
    ImageDecode(image::ImageError),
    // フォントとして読めない（§13 フォントの登録）
    #[cfg(feature = "text")]
    InvalidFont,
}

impl fmt::Display for LonasError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LonasError::AdapterNotFound(error) => write!(f, "GPU のアダプターが見つかりません: {error}"),
            LonasError::UnsupportedAdapter { missing } => write!(f, "GPU のアダプターに必須の機能がありません: {missing}"),
            LonasError::RequestDevice(error) => write!(f, "GPU のデバイスを作れません: {error}"),
            LonasError::CreateSurface(error) => write!(f, "サーフェスを作れません: {error}"),
            LonasError::DeviceLost { reason } => write!(f, "GPU のデバイスが失われました: {reason}"),
            LonasError::UnsupportedSurfaceFormat => write!(f, "サーフェスが sRGB のフォーマットに対応していません"),
            LonasError::UnsupportedSampleCount { requested, supported } => {
                write!(f, "MSAA のサンプル数 {requested} に対応していません（対応しているのは {supported:?}）")
            }
            LonasError::UnsupportedPresentMode(mode) => write!(f, "サーフェスが Present mode {mode:?} に対応していません"),
            LonasError::UnsupportedAlphaMode(mode) => write!(f, "サーフェスが重ね方 {mode:?} に対応していません"),
            LonasError::LimitExceeded { limit, requested, max } => {
                write!(f, "{limit} がアダプターの上限を超えています（{requested} > {max}）")
            }
            LonasError::UnsupportedExternalImage { reason } => write!(f, "外の GPU の絵を使えません: {reason}"),
            LonasError::InvalidShader { message } => write!(f, "WGSL のシェーダーが正しくありません:\n{message}"),
            LonasError::IncompatibleShader { message } => write!(f, "このシェーダーはこの使い方に合いません: {message}"),
            LonasError::TextureSizeMismatch { width, height, len } => write!(
                f,
                "テクスチャの中身の長さが大きさと合いません（{width}×{height} の RGBA は {} バイト、渡したのは {len} バイト）",
                *width as u64 * *height as u64 * 4,
            ),
            LonasError::ExternalTextureSizeMismatch { width, height, frame_width, frame_height } => write!(
                f,
                "外の GPU の絵の大きさ（{frame_width}×{frame_height}）が、登録したテクスチャの大きさ（{width}×{height}）と違います",
            ),
            LonasError::CompressedTextureUpdate => write!(f, "圧縮したテクスチャの中身は替えられません。登録し直してください"),
            LonasError::TextureTooLarge { width, height, max } => {
                write!(f, "テクスチャ（{width}×{height}）が、余白を含めてアトラスの 1 レイヤー（{max}×{max}）に収まりません")
            }
            LonasError::TextureAtlasFull { width, height } => {
                write!(f, "テクスチャアトラスが満ちていて、テクスチャ（{width}×{height}）を置けません（max_layers まで使っています）")
            }
            #[cfg(feature = "image")]
            LonasError::ImageDecode(error) => write!(f, "画像を読み込めません: {error}"),
            #[cfg(feature = "text")]
            LonasError::InvalidFont => write!(f, "フォントを読み込めません"),
        }
    }
}

impl std::error::Error for LonasError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            LonasError::AdapterNotFound(error) => Some(error),
            LonasError::RequestDevice(error) => Some(error),
            LonasError::CreateSurface(error) => Some(error),
            #[cfg(feature = "image")]
            LonasError::ImageDecode(error) => Some(error),
            _ => None,
        }
    }
}

#[cfg(feature = "image")]
impl From<image::ImageError> for LonasError {
    fn from(error: image::ImageError) -> Self {
        LonasError::ImageDecode(error)
    }
}
