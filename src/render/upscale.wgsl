// 描く解像度（§11 描く解像度）：小さく描いた絵を、サーフェスいっぱいに線形で引き伸ばす

@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var source_sampler: sampler;

struct Out {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

// 画面を覆う大きな三角形 1 つ
@vertex
fn vs(@builtin(vertex_index) index: u32) -> Out {
    let uv = vec2(f32((index << 1u) & 2u), f32(index & 2u));
    return Out(vec4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0), uv);
}

// アルファもそのまま写す（透かすサーフェスでも、色はアルファを掛けた値のまま補間される）
@fragment
fn fs(in: Out) -> @location(0) vec4<f32> {
    return textureSampleLevel(source, source_sampler, in.uv, 0.0);
}
