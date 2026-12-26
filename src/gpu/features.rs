// 必須の機能の判定（§8・§11 環境の判定）。機能の有無で描き方を切り替えることはしない
// wgpu 30 では multi_draw_indexed_indirect に専用の機能は要らず、INDIRECT_EXECUTION があれば使える（使えない環境では wgpu が内部で代わりに処理する）

use wgpu::{DownlevelFlags, Features};

// アダプターに求める機能
pub(crate) const REQUIRED_FEATURES: Features = Features::INDIRECT_FIRST_INSTANCE;

// あれば頼む機能。無くても描き方は変わらない（MSAA で選べるサンプル数が 1 と 4 だけになる、§11 アンチエイリアス）
// BC の圧縮は、無ければ register_texture_compressed が使えないだけ（GpuContext::supports_compressed_textures、§11 圧縮したままのテクスチャ）
const OPTIONAL_FEATURES: Features = Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES.union(Features::TEXTURE_COMPRESSION_BC);

// デバイスに頼む機能。adapter はアダプターが持つ機能
pub(crate) fn requested(adapter: Features) -> Features {
    REQUIRED_FEATURES | (adapter & OPTIONAL_FEATURES)
}

// wgpu で必ず使えるサンプル数。ほかの数は、OPTIONAL_FEATURES を頼めたデバイスだけで使える
pub(crate) fn sample_count_needs_optional(sample_count: u32) -> bool {
    !matches!(sample_count, 1 | 4)
}

const REQUIRED_DOWNLEVEL: [(DownlevelFlags, &str); 3] = [
    (DownlevelFlags::VERTEX_STORAGE, "VERTEX_STORAGE（頂点シェーダーでの storage バッファ）"),
    (DownlevelFlags::COMPUTE_SHADERS, "COMPUTE_SHADERS"),
    (DownlevelFlags::INDIRECT_EXECUTION, "INDIRECT_EXECUTION（間接描画）"),
];

// 足りない機能があれば、その名前を返す
pub(crate) fn find_missing(features: Features, downlevel: DownlevelFlags) -> Option<&'static str> {
    if let Some((_, name)) = REQUIRED_DOWNLEVEL.iter().find(|(flag, _)| !downlevel.contains(*flag)) {
        return Some(name);
    }

    if !features.contains(REQUIRED_FEATURES) {
        return Some("INDIRECT_FIRST_INSTANCE（間接描画で 0 以外の first_instance）");
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_support_passes() {
        assert_eq!(find_missing(Features::INDIRECT_FIRST_INSTANCE, DownlevelFlags::all()), None);
    }

    #[test]
    fn optional_feature_is_requested_only_when_available() {
        let optional = Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES | Features::TEXTURE_COMPRESSION_BC;

        assert_eq!(requested(Features::INDIRECT_FIRST_INSTANCE), REQUIRED_FEATURES);
        assert_eq!(requested(Features::all()), REQUIRED_FEATURES | optional);
        assert!(!sample_count_needs_optional(1) && !sample_count_needs_optional(4));
        assert!(sample_count_needs_optional(2) && sample_count_needs_optional(8));
    }

    #[test]
    fn reports_missing_capability() {
        let without_vertex_storage = DownlevelFlags::all() - DownlevelFlags::VERTEX_STORAGE;

        assert!(find_missing(Features::INDIRECT_FIRST_INSTANCE, without_vertex_storage).unwrap().starts_with("VERTEX_STORAGE"));
        assert!(find_missing(Features::empty(), DownlevelFlags::all()).unwrap().starts_with("INDIRECT_FIRST_INSTANCE"));
    }
}
