// BGRA の絵・外の GPU の絵を、アトラスの場所へ写す（§11 外の GPU の絵）
// 写し元は Bgra8Unorm（sRGB の値のまま読む）。読んだ値を線形に直して返し、sRGB のアトラスが sRGB に戻して書く
// 描く範囲は余白を含む場所（シザー）。余白は端の画素を複製する（§11 にじみ対策）

struct Params {
    // アトラス上の、余白を含まない左上（画素）
    origin: vec2<u32>,
    // 絵の大きさ（画素）
    size: vec2<u32>,
}

@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var<uniform> params: Params;

@vertex
fn vs(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    // 画面全体を覆う三角形
    let uv = vec2(f32((index << 1u) & 2u), f32(index & 2u));
    return vec4(uv * 2.0 - 1.0, 0.0, 1.0);
}

fn to_linear(c: vec3<f32>) -> vec3<f32> {
    let low = c / 12.92;
    let high = pow((c + 0.055) / 1.055, vec3(2.4));
    return select(high, low, c <= vec3(0.04045));
}

@fragment
fn fs(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(floor(position.xy)) - vec2<i32>(params.origin);
    let clamped = clamp(pixel, vec2(0), vec2<i32>(params.size) - 1);
    // 読む値は R, G, B, A の順（Bgra8Unorm の並びは GPU が直す）
    let color = textureLoad(source, clamped, 0);
    return vec4(to_linear(color.rgb), color.a);
}
