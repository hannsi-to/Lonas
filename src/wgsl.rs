// ユーザーのシェーダーと Lonas の間の約束事（§11 シェーダーとの約束事）

// ユーザーが自分の WGSL の先頭につなげて登録する struct の定義
// バインディングの宣言は番号が BindingConfig 次第のため、ユーザーが書く
//
// let src = format!("{}{}", lonas::wgsl::STRUCTS, MY_WGSL);
// let shader = resource_manager.register_shader(&src)?;
pub const STRUCTS: &str = r#"
struct Instance2D {
    color: vec4<f32>,
    position: vec2<f32>,
    scale: vec2<f32>,
    rotation: f32,
    visibility: u32,
    texture_slot: u32,
    uniform_index: u32,
}

struct Instance3D {
    transform: mat4x4<f32>,
    color: vec4<f32>,
    visibility: u32,
    texture_slot: u32,
    uniform_index: u32,
    _pad: u32,
}

struct Camera {
    view_projection: mat4x4<f32>,
    view_projection_no_jitter: mat4x4<f32>,
    view: mat4x4<f32>,
    position: vec4<f32>,
    viewport_size: vec2<f32>,
    jitter: vec2<f32>,
}

struct TextureRect {
    rect: vec4<f32>,
    layer: u32,
}
"#;

// GPU 上の大きさ（バイト）。Rust 側の詰め方（instance.rs）と、シェーダーの検査（段階 6）で使う
pub(crate) const INSTANCE_2D_SIZE: u32 = 48;
pub(crate) const INSTANCE_3D_SIZE: u32 = 96;
#[allow(dead_code)] // 段階 6（カメラの転送）で使う
pub(crate) const CAMERA_SIZE: u32 = 224;
#[allow(dead_code)] // 段階 7（texture_rects）で使う
pub(crate) const TEXTURE_RECT_SIZE: u32 = 32;
pub(crate) const GLYPH_RECT_SIZE: u32 = 32;
// LonasClip の大きさ（§10 切り取り）
pub(crate) const CLIP_SIZE: u32 = 176;
// array<LonasTextureInfo, 8> の大きさ（§10 何枚かのテクスチャ）
pub(crate) const TEXTURE_INFO_SIZE: u32 = 256;

// 切り取りの struct の定義（§10 切り取り）。clip() が先頭に付ける
const CLIP_STRUCTS: &str = r#"
struct LonasClipRounded {
    // x・y が小さい方の角と大きい方の角（カメラの座標）
    rect: vec4<f32>,
    // 角ごとの半径。(x, y) の角から辺を回る順
    radii: vec4<f32>,
}

struct LonasClip {
    // 描画先の画素 → カメラの座標：xy * 画素の x + zw * 画素の y + origin.xy
    pixel_to_world: vec4<f32>,
    // xy：画素 (0, 0) のカメラの座標。z：カメラの座標の 1 あたりの画素の数
    origin: vec4<f32>,
    rounded: array<LonasClipRounded, 4>,
    rounded_count: u32,
    // マスクのレイヤー。0xffffffff ならマスクなし
    mask_layer: u32,
    mask_invert: u32,
    _pad: u32,
}
"#;

// 切り取り（§10 切り取り）の宣言と関数。STRUCTS と同じく、自分の WGSL の先頭につなげる
// バインディングの番号が BindingConfig 次第のため、設定から WGSL を作る。宣言する名前は lonas_clips・lonas_instance_clips・lonas_masks
//
// lonas_clip_index(instance_index)：頂点シェーダーで、そのインスタンスの切り取りの番号を読む。@interpolate(flat) でフラグメントへ渡す
// lonas_clip_coverage(position, clip_index)：フラグメントシェーダーで、@builtin(position) の画素の濃さ（0〜1）を返す。アルファに掛ける
//   角の丸い四角（Object2D::clip_rounded）とマスク（Object2D::mask）を見る。縁は 1 画素の幅でなめらか
//   四角（Object2D::clip_rect）は Lonas が描く時に set_scissor_rect で切るため、この関数を呼ばなくても効く
//   番号 0 は切り取りなし（1 を返す）
//
// let src = format!("{}{}{}", lonas::wgsl::STRUCTS, lonas::wgsl::clip(&config.bindings), MY_WGSL);
pub fn clip(bindings: &crate::config::BindingConfig) -> String {
    let (clips, instance_clips, masks) = (bindings.clips, bindings.instance_clips, bindings.masks);

    format!(
        "{CLIP_STRUCTS}
@group({}) @binding({}) var<storage, read> lonas_clips: array<LonasClip>;
@group({}) @binding({}) var<storage, read> lonas_instance_clips: array<u32>;
@group({}) @binding({}) var lonas_masks: texture_2d_array<f32>;

fn lonas_clip_index(instance_index: u32) -> u32 {{
    return lonas_instance_clips[instance_index];
}}

// 角の丸い四角からの距離（カメラの座標。外が正）
fn lonas_rounded_distance(p: vec2<f32>, rounded: LonasClipRounded) -> f32 {{
    let center = (rounded.rect.xy + rounded.rect.zw) * 0.5;
    let half = max((rounded.rect.zw - rounded.rect.xy) * 0.5, vec2(0.0));
    let q = p - center;
    var radius = select(rounded.radii.z, rounded.radii.y, q.y < 0.0);
    if (q.x < 0.0) {{
        radius = select(rounded.radii.w, rounded.radii.x, q.y < 0.0);
    }}
    radius = clamp(radius, 0.0, min(half.x, half.y));
    let d = abs(q) - half + vec2(radius);
    return length(max(d, vec2(0.0))) + min(max(d.x, d.y), 0.0) - radius;
}}

fn lonas_clip_coverage(position: vec4<f32>, clip_index: u32) -> f32 {{
    if (clip_index == 0u) {{
        return 1.0;
    }}

    let clip = &lonas_clips[clip_index];
    let world = (*clip).pixel_to_world.xy * position.x + (*clip).pixel_to_world.zw * position.y + (*clip).origin.xy;
    var coverage = 1.0;

    for (var i = 0u; i < min((*clip).rounded_count, 4u); i++) {{
        let distance = lonas_rounded_distance(world, (*clip).rounded[i]) * (*clip).origin.z;
        coverage = min(coverage, clamp(0.5 - distance, 0.0, 1.0));
    }}

    if ((*clip).mask_layer != 0xffffffffu) {{
        let size = vec2<i32>(textureDimensions(lonas_masks));
        let texel = clamp(vec2<i32>(floor(position.xy)), vec2(0), size - vec2(1));
        let density = textureLoad(lonas_masks, texel, i32((*clip).mask_layer), 0).r;
        coverage *= select(density, 1.0 - density, (*clip).mask_invert != 0u);
    }}

    return coverage;
}}
",
        clips.group, clips.binding, instance_clips.group, instance_clips.binding, masks.group, masks.binding,
    )
}

// Object2D::bind_texture で結んだテクスチャ（§10 何枚かのテクスチャ）の宣言と関数。STRUCTS と同じく、自分の WGSL の先頭につなげる
// BindingConfig::textures から続けて 17 個の番号を使う。宣言する名前は lonas_texture_0〜7・lonas_sampler_0〜7・lonas_textures
//
// lonas_sample(i, uv)：i 番（0〜7）の絵を uv（0〜1、左上が原点）で読む。0〜1 の外は bind_texture の AddressMode で読む。
//   アトラスの絵でも隣の絵は見えない。結んでいない番号は透明な黒。textureSample と同じく、フラグメントシェーダーの一様な流れで呼ぶ
// lonas_sample_level(i, uv, level)：ミップマップの段を決めて読む（頂点シェーダー・一様でない流れでも呼べる）
// lonas_sample_grad(i, uv, ddx, ddy)：uv の微分を渡して読む（一様でない流れでも呼べる）
// lonas_texture_size(i)：i 番の絵の大きさ（画素）。結んでいなければ 0
//
// let src = format!("{}{}{}", lonas::wgsl::STRUCTS, lonas::wgsl::textures(&config.bindings), MY_WGSL);
pub fn textures(bindings: &crate::config::BindingConfig) -> String {
    let group = bindings.textures.group;
    let base = bindings.textures.binding;
    let mut out = String::from(
        r#"
struct LonasTextureInfo {
    // 絵の範囲の UV（xy = 左上、zw = 大きさ）。色の絵は (0, 0, 1, 1)
    rect: vec4<f32>,
    // 絵の大きさ（画素）
    size: vec2<f32>,
    // 0〜1 ビット：横の読み方、2〜3 ビット：縦の読み方（0 = 伸ばす、1 = 繰り返す、2 = 折り返す）。4 ビット：アトラスの絵（シェーダーで範囲に直す）
    flags: u32,
    _pad: u32,
}
"#,
    );

    for i in 0..8 {
        out.push_str(&format!("@group({group}) @binding({}) var lonas_texture_{i}: texture_2d<f32>;\n", base + i));
    }
    for i in 0..8 {
        out.push_str(&format!("@group({group}) @binding({}) var lonas_sampler_{i}: sampler;\n", base + 8 + i));
    }
    out.push_str(&format!("@group({group}) @binding({}) var<uniform> lonas_textures: array<LonasTextureInfo, 8>;\n", base + 16));
    out.push_str(
        r#"
fn lonas_wrap(x: f32, mode: u32) -> f32 {
    if (mode == 1u) {
        return fract(x);
    }
    if (mode == 2u) {
        let t = fract(x * 0.5) * 2.0;
        return 1.0 - abs(1.0 - t);
    }
    return x;
}

// アトラスの絵は、読み方をここで行い、端の画素の中心より外を読まないようにして範囲へ直す
fn lonas_texture_uv(i: u32, uv: vec2<f32>) -> vec2<f32> {
    let info = lonas_textures[i];
    if ((info.flags & 16u) == 0u) {
        return uv;
    }
    let wrapped = vec2(lonas_wrap(uv.x, info.flags & 3u), lonas_wrap(uv.y, (info.flags >> 2u) & 3u));
    let half_texel = 0.5 / max(info.size, vec2(1.0));
    return info.rect.xy + clamp(wrapped, half_texel, vec2(1.0) - half_texel) * info.rect.zw;
}

fn lonas_sample_grad(i: u32, uv: vec2<f32>, ddx: vec2<f32>, ddy: vec2<f32>) -> vec4<f32> {
    let p = lonas_texture_uv(i, uv);
    let scale = lonas_textures[i].rect.zw;
    let gx = ddx * scale;
    let gy = ddy * scale;
    switch i {
        case 0u: { return textureSampleGrad(lonas_texture_0, lonas_sampler_0, p, gx, gy); }
        case 1u: { return textureSampleGrad(lonas_texture_1, lonas_sampler_1, p, gx, gy); }
        case 2u: { return textureSampleGrad(lonas_texture_2, lonas_sampler_2, p, gx, gy); }
        case 3u: { return textureSampleGrad(lonas_texture_3, lonas_sampler_3, p, gx, gy); }
        case 4u: { return textureSampleGrad(lonas_texture_4, lonas_sampler_4, p, gx, gy); }
        case 5u: { return textureSampleGrad(lonas_texture_5, lonas_sampler_5, p, gx, gy); }
        case 6u: { return textureSampleGrad(lonas_texture_6, lonas_sampler_6, p, gx, gy); }
        case 7u: { return textureSampleGrad(lonas_texture_7, lonas_sampler_7, p, gx, gy); }
        default: { return vec4(0.0); }
    }
}

fn lonas_sample_level(i: u32, uv: vec2<f32>, level: f32) -> vec4<f32> {
    let p = lonas_texture_uv(i, uv);
    switch i {
        case 0u: { return textureSampleLevel(lonas_texture_0, lonas_sampler_0, p, level); }
        case 1u: { return textureSampleLevel(lonas_texture_1, lonas_sampler_1, p, level); }
        case 2u: { return textureSampleLevel(lonas_texture_2, lonas_sampler_2, p, level); }
        case 3u: { return textureSampleLevel(lonas_texture_3, lonas_sampler_3, p, level); }
        case 4u: { return textureSampleLevel(lonas_texture_4, lonas_sampler_4, p, level); }
        case 5u: { return textureSampleLevel(lonas_texture_5, lonas_sampler_5, p, level); }
        case 6u: { return textureSampleLevel(lonas_texture_6, lonas_sampler_6, p, level); }
        case 7u: { return textureSampleLevel(lonas_texture_7, lonas_sampler_7, p, level); }
        default: { return vec4(0.0); }
    }
}

fn lonas_sample(i: u32, uv: vec2<f32>) -> vec4<f32> {
    return lonas_sample_grad(i, uv, dpdx(uv), dpdy(uv));
}

fn lonas_texture_size(i: u32) -> vec2<f32> {
    return lonas_textures[i].size;
}
"#,
    );
    out
}

// グリフのアトラスを読む関数（§13 シェーダー）。STRUCTS と同じく、自分の WGSL の先頭につなげる
// アトラス・サンプラー・表の要素を引数で受け取る（WGSL ではストレージの配列を関数に渡しにくいため）
//
// let rect = glyph_rects[slot];
// let coverage = lonas_glyph_bitmap(glyph_atlas_r8, glyph_sampler, rect, in.uv);
pub const GLYPH: &str = r#"
struct GlyphRect {
    rect: vec4<f32>,
    layer: u32,
    // Sdf / Msdf：距離の幅（画素）と 1 em の大きさ（画素）
    distance_range: f32,
    em_size: f32,
    _reserved: u32,
}

// Bitmap：覆い率（0〜1）
fn lonas_glyph_bitmap(atlas: texture_2d_array<f32>, atlas_sampler: sampler, rect: GlyphRect, uv: vec2<f32>) -> f32 {
    return textureSample(atlas, atlas_sampler, rect.rect.xy + uv * rect.rect.zw, rect.layer).r;
}

// 距離（画素、内側が正）を、画面上の 1 画素の幅でぼかして覆い率にする
fn lonas_glyph_distance_coverage(value: f32, rect: GlyphRect, thickening: f32) -> f32 {
    // 番号 0（塗りつぶし）は距離の幅を持たない。値は 1 のため内側
    let range = select(rect.distance_range, 1.0, rect.distance_range == 0.0);
    let distance = (value - 0.5) * range + thickening * rect.em_size;
    let width = max(fwidth(distance), 1e-4);
    return clamp(distance / width + 0.5, 0.0, 1.0);
}

// Sdf：1 チャンネルの距離。thickening は境目を外にずらす量（em、normal.y）
fn lonas_glyph_sdf(atlas: texture_2d_array<f32>, atlas_sampler: sampler, rect: GlyphRect, uv: vec2<f32>, thickening: f32) -> f32 {
    let value = textureSample(atlas, atlas_sampler, rect.rect.xy + uv * rect.rect.zw, rect.layer).r;
    return lonas_glyph_distance_coverage(value, rect, thickening);
}

fn lonas_median(a: f32, b: f32, c: f32) -> f32 {
    return max(min(a, b), min(max(a, b), c));
}

// Msdf：MTSDF の rgb の中央値で角を保つ。thickening は境目を外にずらす量（em、normal.y）
fn lonas_glyph_msdf(atlas: texture_2d_array<f32>, atlas_sampler: sampler, rect: GlyphRect, uv: vec2<f32>, thickening: f32) -> f32 {
    let sample = textureSample(atlas, atlas_sampler, rect.rect.xy + uv * rect.rect.zw, rect.layer);
    return lonas_glyph_distance_coverage(lonas_median(sample.r, sample.g, sample.b), rect, thickening);
}
"#;

// シェーダーを使う次元。text_shader が作るシェーダーの次元（§13 シェーダー）と、ResourceManager::shader_fits（§11 シェーダーとの約束事）に使う
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Dimension {
    D2,
    D3,
}

// テキスト用の完成品のシェーダー（§13 シェーダー）。バインディング番号が BindingConfig 次第のため、設定から WGSL を作る
// Vector 用は頂点の色（× インスタンスの色）をそのまま出す。STRUCTS を含むため、そのまま register_shader に渡せる
//
// let src = lonas::wgsl::text_shader(&config.bindings, GlyphMethod::Vector, Dimension::D2);
// let shader = resource_manager.register_shader(&src)?;
#[cfg(feature = "text")]
pub fn text_shader(bindings: &crate::config::BindingConfig, method: crate::text::GlyphMethod, dimension: Dimension) -> String {
    use crate::text::GlyphMethod;

    let (instance, world) = match dimension {
        Dimension::D2 => (
            "Instance2D",
            "let c = cos(inst.rotation);
    let s = sin(inst.rotation);
    let local = position.xy * inst.scale;
    let world = vec4(vec2(local.x * c - local.y * s, local.x * s + local.y * c) + inst.position, position.z, 1.0);",
        ),
        Dimension::D3 => ("Instance3D", "let world = inst.transform * vec4(position, 1.0);"),
    };
    let (camera, instances, order) = (bindings.camera, bindings.instances, bindings.instance_order);
    let clip = clip(bindings);
    let common = format!(
        "{STRUCTS}{clip}
@group({}) @binding({}) var<uniform> camera: Camera;
@group({}) @binding({}) var<storage, read> instances: array<{instance}>;
@group({}) @binding({}) var<storage, read> instance_order: array<u32>;
",
        camera.group, camera.binding, instances.group, instances.binding, order.group, order.binding,
    );

    match method {
        GlyphMethod::Vector => format!(
            "{common}
struct LonasTextOut {{ @builtin(position) clip: vec4<f32>, @location(0) color: vec4<f32>, @location(1) @interpolate(flat) clip_index: u32 }}

@vertex
fn vs(@location(0) position: vec3<f32>, @location(1) color: vec4<f32>, @builtin(instance_index) index: u32) -> LonasTextOut {{
    let inst = instances[instance_order[index]];
    {world}
    return LonasTextOut(camera.view_projection * world, color * inst.color, lonas_clip_index(index));
}}

@fragment
fn fs(in: LonasTextOut) -> @location(0) vec4<f32> {{
    return vec4(in.color.rgb, in.color.a * lonas_clip_coverage(in.clip, in.clip_index));
}}
"
        ),
        // 頂点の色 × 覆い率。VertexLayout::PositionColorUvNormal で描く（normal.x がグリフの番号、normal.y が太らせる量）
        GlyphMethod::Bitmap { .. } | GlyphMethod::Sdf | GlyphMethod::Msdf => {
            method.check_feature();

            let (sampler, rects) = (bindings.glyph_sampler, bindings.glyph_rects);
            let (atlas, coverage) = match method {
                GlyphMethod::Msdf => (bindings.glyph_atlas_rgba, "lonas_glyph_msdf(glyph_atlas, glyph_sampler, glyph_rects[in.slot], in.uv, in.thickening)"),
                GlyphMethod::Sdf => (bindings.glyph_atlas_r8, "lonas_glyph_sdf(glyph_atlas, glyph_sampler, glyph_rects[in.slot], in.uv, in.thickening)"),
                _ => (bindings.glyph_atlas_r8, "lonas_glyph_bitmap(glyph_atlas, glyph_sampler, glyph_rects[in.slot], in.uv)"),
            };

            format!(
                "{common}{GLYPH}
@group({}) @binding({}) var glyph_atlas: texture_2d_array<f32>;
@group({}) @binding({}) var glyph_sampler: sampler;
@group({}) @binding({}) var<storage, read> glyph_rects: array<GlyphRect>;

struct LonasTextOut {{
    @builtin(position) clip: vec4<f32>,
    @location(0) color: vec4<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) @interpolate(flat) slot: u32,
    @location(3) thickening: f32,
    @location(4) @interpolate(flat) clip_index: u32,
}}

@vertex
fn vs(
    @location(0) position: vec3<f32>,
    @location(1) color: vec4<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) normal: vec3<f32>,
    @builtin(instance_index) index: u32,
) -> LonasTextOut {{
    let inst = instances[instance_order[index]];
    {world}
    return LonasTextOut(camera.view_projection * world, color * inst.color, uv, u32(normal.x + 0.5), normal.y, lonas_clip_index(index));
}}

@fragment
fn fs(in: LonasTextOut) -> @location(0) vec4<f32> {{
    let coverage = {coverage} * lonas_clip_coverage(in.clip, in.clip_index);
    return vec4(in.color.rgb, in.color.a * coverage);
}}
",
                atlas.group, atlas.binding, sampler.group, sampler.binding, rects.group, rects.binding,
            )
        }
    }
}
