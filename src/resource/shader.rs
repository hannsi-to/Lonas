// WGSL の検査と解析（§11 ResourceManager・シェーダーとの約束事・uniform の型の検査）

use std::collections::{HashMap, HashSet};

use naga::proc::Layouter;
use naga::valid::{Capabilities, ModuleInfo, ValidationFlags, Validator};
use naga::{AddressSpace, ArraySize, Binding, Handle, ImageClass, ImageDimension, ScalarKind, ShaderStage, StorageAccess, Type, TypeInner};

use crate::config::BindingConfig;
use crate::error::LonasError;
use crate::vertex::VertexLayout;
use crate::wgsl::{CAMERA_SIZE, CLIP_SIZE, Dimension, GLYPH_RECT_SIZE, INSTANCE_2D_SIZE, INSTANCE_3D_SIZE, TEXTURE_INFO_SIZE, TEXTURE_RECT_SIZE};

// シェーダーの中のバインディングの種類
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum BindingKind {
    Uniform,
    Storage { read_only: bool },
    // texture_2d_array<f32>（マルチサンプルでない）。アトラスの形（§11 TextureAtlas）
    Texture2dArray,
    // texture_2d<f32>（マルチサンプルでない）。bind_texture で結ぶ絵（§10 何枚かのテクスチャ）
    Texture2d,
    // 比較をしない sampler
    Sampler,
    // そのほかのテクスチャ・サンプラーなど
    Handle,
}

// 実行時に長さが決まる配列（array<T>）の要素
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct ArrayElement {
    pub size: u32,
    pub stride: u32,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct BindingInfo {
    pub kind: BindingKind,
    // 変数の型の大きさ。実行時に長さが決まる配列は要素 0 個分（WGSL の規則）
    pub size: u32,
    pub array_element: Option<ArrayElement>,
}

// 段階 6 で、BindingConfig の位置にある変数の型の大きさを検査するために使う
#[derive(Clone, Debug, Default)]
pub(crate) struct ShaderReflection {
    bindings: HashMap<(u32, u32), BindingInfo>,
    // 頂点・フラグメントシェーダーが使うバインディング。使わない宣言は wgpu も見ない
    used_bindings: HashSet<(u32, u32)>,
    // フラグメントシェーダーが書く @location。TAA の動きのベクトル（@location(1)）を書くかを見る（段階 8）
    fragment_outputs: Vec<u32>,
    // 頂点シェーダーが読む頂点の要素の @location（§11 シェーダーとの約束事：頂点）
    vertex_inputs: Vec<u32>,
    // フラグメントシェーダーが lonas_clip_coverage を呼ぶか（§10 切り取り）
    uses_clip: bool,
}

impl ShaderReflection {
    pub(crate) fn binding(&self, group: u32, binding: u32) -> Option<BindingInfo> {
        self.bindings.get(&(group, binding)).copied()
    }

    pub(crate) fn uses_clip(&self) -> bool {
        self.uses_clip
    }

    pub(crate) fn writes_fragment_output(&self, location: u32) -> bool {
        self.fragment_outputs.contains(&location)
    }

    // uniform の配列（BindingConfig::uniform の位置の var<storage, read> の配列）の要素の大きさ。なければ None（§11 uniform）
    pub(crate) fn uniform_size(&self, bindings: &BindingConfig) -> Option<u32> {
        let slot = bindings.uniform;

        self.binding(slot.group, slot.binding)
            .filter(|info| info.kind == BindingKind::Storage { read_only: true })
            .and_then(|info| info.array_element)
            .map(|element| element.size)
    }
}

#[derive(Debug)]
pub(crate) struct CheckedShader {
    pub module: naga::Module,
    pub reflection: ShaderReflection,
}

// naga で WGSL を読み、検査する。誤りがあれば位置を含むメッセージで Err
pub(crate) fn check_wgsl(source: &str) -> Result<CheckedShader, LonasError> {
    let module = naga::front::wgsl::parse_str(source)
        .map_err(|error| LonasError::InvalidShader { message: error.emit_to_string(source) })?;

    // 機能の有無はアダプター次第のため、ここでは既定の範囲で検査する。最終的な検査は GPU 上で作るとき（段階 4 以降）
    let info = Validator::new(ValidationFlags::all(), Capabilities::default())
        .validate(&module)
        .map_err(|error| LonasError::InvalidShader { message: error.emit_to_string(source) })?;

    let reflection = reflect(&module, &info)
        .map_err(|error| LonasError::InvalidShader { message: format!("型の大きさを求められません: {error}") })?;

    Ok(CheckedShader { module, reflection })
}

fn reflect(module: &naga::Module, info: &ModuleInfo) -> Result<ShaderReflection, naga::proc::LayoutError> {
    let mut layouter = Layouter::default();
    layouter.update(module.to_ctx())?;

    let mut bindings = HashMap::new();
    let mut used_bindings = HashSet::new();

    for (handle, variable) in module.global_variables.iter() {
        let Some(binding) = &variable.binding else { continue };

        let kind = match (variable.space, &module.types[variable.ty].inner) {
            (AddressSpace::Uniform, _) => BindingKind::Uniform,
            (AddressSpace::Storage { access }, _) => BindingKind::Storage { read_only: !access.contains(StorageAccess::STORE) },
            (
                _,
                TypeInner::Image {
                    dim: ImageDimension::D2,
                    arrayed: true,
                    class: ImageClass::Sampled { kind: ScalarKind::Float, multi: false },
                },
            ) => BindingKind::Texture2dArray,
            (
                _,
                TypeInner::Image {
                    dim: ImageDimension::D2,
                    arrayed: false,
                    class: ImageClass::Sampled { kind: ScalarKind::Float, multi: false },
                },
            ) => BindingKind::Texture2d,
            (_, TypeInner::Sampler { comparison: false }) => BindingKind::Sampler,
            _ => BindingKind::Handle,
        };
        let array_element = match module.types[variable.ty].inner {
            TypeInner::Array { base, size: ArraySize::Dynamic, stride } => {
                Some(ArrayElement { size: layouter[base].size, stride })
            }
            _ => None,
        };
        let used = module
            .entry_points
            .iter()
            .enumerate()
            .any(|(index, entry)| entry.stage != ShaderStage::Compute && !info.get_entry_point(index)[handle].is_empty());

        if used {
            used_bindings.insert((binding.group, binding.binding));
        }

        bindings.insert(
            (binding.group, binding.binding),
            BindingInfo { kind, size: layouter[variable.ty].size, array_element },
        );
    }

    let fragment_outputs = module
        .entry_points
        .iter()
        .filter(|entry| entry.stage == ShaderStage::Fragment)
        .flat_map(|entry| outputs(module, &entry.function))
        .map(|io| io.location)
        .collect();
    let vertex_inputs = module
        .entry_points
        .iter()
        .filter(|entry| entry.stage == ShaderStage::Vertex)
        .flat_map(|entry| inputs(module, &entry.function))
        .map(|io| io.location)
        .collect();

    let uses_clip = module
        .entry_points
        .iter()
        .filter(|entry| entry.stage == ShaderStage::Fragment)
        .any(|entry| calls_function(module, &entry.function, CLIP_FUNCTION, &mut HashSet::new()));

    Ok(ShaderReflection { bindings, used_bindings, fragment_outputs, vertex_inputs, uses_clip })
}

// lonas::wgsl::clip の、切り取りの濃さを返す関数の名前
const CLIP_FUNCTION: &str = "lonas_clip_coverage";

// function の中から（呼ぶ関数の中も含めて）name の関数を呼ぶか
fn calls_function(module: &naga::Module, function: &naga::Function, name: &str, seen: &mut HashSet<Handle<naga::Function>>) -> bool {
    fn walk(module: &naga::Module, block: &naga::Block, name: &str, seen: &mut HashSet<Handle<naga::Function>>) -> bool {
        use naga::Statement;

        block.iter().any(|statement| match statement {
            Statement::Block(inner) => walk(module, inner, name, seen),
            Statement::If { accept, reject, .. } => walk(module, accept, name, seen) || walk(module, reject, name, seen),
            Statement::Switch { cases, .. } => cases.iter().any(|case| walk(module, &case.body, name, seen)),
            Statement::Loop { body, continuing, .. } => walk(module, body, name, seen) || walk(module, continuing, name, seen),
            Statement::Call { function, .. } => {
                let called = &module.functions[*function];

                called.name.as_deref() == Some(name) || (seen.insert(*function) && walk(module, &called.body, name, seen))
            }
            _ => false,
        })
    }

    walk(module, &function.body, name, seen)
}

// 入口の関数の引数・戻り値のうち、@location を持つもの（struct の中も見る）
struct LocationIo {
    location: u32,
    ty: Handle<Type>,
    binding: Binding,
}

fn location_io(module: &naga::Module, binding: Option<&Binding>, ty: Handle<Type>, out: &mut Vec<LocationIo>) {
    match (binding, &module.types[ty].inner) {
        (Some(binding @ Binding::Location { location, .. }), _) => out.push(LocationIo { location: *location, ty, binding: binding.clone() }),
        (None, TypeInner::Struct { members, .. }) => {
            for member in members {
                location_io(module, member.binding.as_ref(), member.ty, out);
            }
        }
        _ => {}
    }
}

fn inputs(module: &naga::Module, function: &naga::Function) -> Vec<LocationIo> {
    let mut out = Vec::new();

    for argument in &function.arguments {
        location_io(module, argument.binding.as_ref(), argument.ty, &mut out);
    }

    out
}

fn outputs(module: &naga::Module, function: &naga::Function) -> Vec<LocationIo> {
    let mut out = Vec::new();

    if let Some(result) = &function.result {
        location_io(module, result.binding.as_ref(), result.ty, &mut out);
    }

    out
}

// f32 のスカラー・ベクトル（頂点の要素・描画先の色の形）
fn is_f32_value(module: &naga::Module, ty: Handle<Type>) -> bool {
    match module.types[ty].inner {
        TypeInner::Scalar(scalar) | TypeInner::Vector { scalar, .. } => scalar.kind == ScalarKind::Float && scalar.width == 4,
        _ => false,
    }
}

// マスク（§10 切り取り）へ描く時のモジュール。フラグメントシェーダーの @location(0) の vec4<f32> を (a, a, a, a) に替える
// マスクの画像は R8Unorm で赤しか持たず、Max のブレンドは係数を変えられないため、アルファ（濃さ）をシェーダーの中で赤へ移す
// @location(0) が vec4<f32> でない時は替えない（赤をそのまま使う）
pub(crate) fn mask_module(module: &naga::Module) -> naga::Module {
    let mut module = module.clone();
    let vec4_f32 = |module: &naga::Module, ty: Handle<Type>| {
        matches!(
            module.types[ty].inner,
            TypeInner::Vector { size: naga::VectorSize::Quad, scalar } if scalar.kind == ScalarKind::Float && scalar.width == 4
        )
    };

    for index in 0..module.entry_points.len() {
        if module.entry_points[index].stage != ShaderStage::Fragment {
            continue;
        }

        let Some(result) = module.entry_points[index].function.result.clone() else { continue };
        // 返す値の形：vec4<f32> そのもの（None）か、struct の何番目の項目か（Some）
        let target = match (&result.binding, &module.types[result.ty].inner) {
            (Some(Binding::Location { location: 0, .. }), _) if vec4_f32(&module, result.ty) => None,
            (None, TypeInner::Struct { members, .. }) => {
                let Some(member) = members.iter().position(|member| {
                    matches!(member.binding, Some(Binding::Location { location: 0, .. })) && vec4_f32(&module, member.ty)
                }) else {
                    continue;
                };
                Some((member as u32, members.len() as u32))
            }
            _ => continue,
        };

        let function = &mut module.entry_points[index].function;
        let body = std::mem::take(&mut function.body);
        function.body = splat_alpha_returns(function, body, result.ty, target);
    }

    module
}

fn splat_alpha_returns(function: &mut naga::Function, block: naga::Block, ty: Handle<Type>, target: Option<(u32, u32)>) -> naga::Block {
    use naga::{Expression, Statement};

    let mut out = naga::Block::with_capacity(block.len());

    for (statement, span) in block.span_into_iter() {
        let statement = match statement {
            Statement::Return { value: Some(value) } => {
                let mut append = |expression| function.expressions.append(expression, span);
                let (first, splat) = match target {
                    None => {
                        let alpha = append(Expression::AccessIndex { base: value, index: 3 });
                        (alpha, append(Expression::Splat { size: naga::VectorSize::Quad, value: alpha }))
                    }
                    Some((member, count)) => {
                        let color = append(Expression::AccessIndex { base: value, index: member });
                        let alpha = append(Expression::AccessIndex { base: color, index: 3 });
                        let splat = append(Expression::Splat { size: naga::VectorSize::Quad, value: alpha });
                        let components = (0..count)
                            .map(|index| match index == member {
                                true => splat,
                                false => append(Expression::AccessIndex { base: value, index }),
                            })
                            .collect();
                        (color, append(Expression::Compose { ty, components }))
                    }
                };
                out.push(Statement::Emit(naga::Range::new_from_bounds(first, splat)), span);
                Statement::Return { value: Some(splat) }
            }
            Statement::Block(block) => Statement::Block(splat_alpha_returns(function, block, ty, target)),
            Statement::If { condition, accept, reject } => Statement::If {
                condition,
                accept: splat_alpha_returns(function, accept, ty, target),
                reject: splat_alpha_returns(function, reject, ty, target),
            },
            Statement::Switch { selector, cases } => Statement::Switch {
                selector,
                cases: cases
                    .into_iter()
                    .map(|case| naga::SwitchCase { body: splat_alpha_returns(function, case.body, ty, target), ..case })
                    .collect(),
            },
            Statement::Loop { body, continuing, break_if } => Statement::Loop {
                body: splat_alpha_returns(function, body, ty, target),
                continuing: splat_alpha_returns(function, continuing, ty, target),
                break_if,
            },
            statement => statement,
        };
        out.push(statement, span);
    }

    out
}

// Lonas の約束事（§11 シェーダーとの約束事）に合うかを、2D / 3D・VertexLayout に依らない範囲で調べる（register_shader）
// 合わないシェーダーは、描く時（end_frame）にパイプラインを作れず止まるため、登録の時点で Err にする
pub(crate) fn check_conventions(shader: &CheckedShader, bindings: &BindingConfig) -> Result<(), String> {
    let module = &shader.module;
    let reflection = &shader.reflection;
    let entry = |stage: ShaderStage, name: &str| {
        let mut entries = module.entry_points.iter().filter(|entry| entry.stage == stage);

        match (entries.next(), entries.next()) {
            (Some(entry), None) => Ok(entry),
            (None, _) => Err(format!("@{name} の入口の関数がありません。1 つ書いてください")),
            (Some(_), Some(_)) => Err(format!("@{name} の入口の関数が 2 つ以上あります。Lonas は入口を名前で選ばないため、1 つにしてください")),
        }
    };
    let vertex = entry(ShaderStage::Vertex, "vertex")?;
    let fragment = entry(ShaderStage::Fragment, "fragment")?;

    // 頂点の要素：@location は 0〜3、型は f32 のスカラーかベクトル
    for input in inputs(module, &vertex.function) {
        if input.location > 3 {
            return Err(format!("頂点シェーダーの入力 @location({}) は使えません。頂点の要素は @location(0)〜(3) です", input.location));
        }
        if !is_f32_value(module, input.ty) {
            return Err(format!("頂点シェーダーの入力 @location({}) は f32 のスカラーかベクトルにしてください", input.location));
        }
    }

    // 描画先の色：@location(0) を f32 で書く
    let fragment_outputs = outputs(module, &fragment.function);

    match fragment_outputs.iter().find(|output| output.location == 0) {
        Some(output) if is_f32_value(module, output.ty) => {}
        Some(_) => return Err("フラグメントシェーダーの出力 @location(0) は f32 のベクトルにしてください".to_owned()),
        None => return Err("フラグメントシェーダーが @location(0)（描画先の色）を書いていません".to_owned()),
    }

    // 頂点シェーダーの出力とフラグメントシェーダーの入力は、@location ごとに型と補間の指定を揃える
    let vertex_outputs = outputs(module, &vertex.function);

    for input in inputs(module, &fragment.function) {
        let matched = vertex_outputs.iter().find(|output| output.location == input.location);
        let same = matched.is_some_and(|output| {
            let interpolation = |binding: &Binding| match binding {
                Binding::Location { interpolation, sampling, .. } => (*interpolation, *sampling),
                Binding::BuiltIn(_) => (None, None),
            };

            module.types[output.ty].inner == module.types[input.ty].inner && interpolation(&output.binding) == interpolation(&input.binding)
        });

        if !same {
            return Err(format!(
                "フラグメントシェーダーの入力 @location({}) が、頂点シェーダーの出力と合いません（ないか、型・補間の指定が違う）",
                input.location,
            ));
        }
    }

    // バインディング：BindingConfig の位置にあるものは種類と大きさ、それ以外の場所は使わないこと
    let slots = bindings.slots();
    let mut places: Vec<&(u32, u32)> = reflection.bindings.keys().collect();
    places.sort();

    for &(group, binding) in places {
        let info = reflection.bindings[&(group, binding)];
        let Some(&(name, _)) = slots.iter().find(|(_, slot)| (slot.group, slot.binding) == (group, binding)) else {
            if reflection.used_bindings.contains(&(group, binding)) {
                return Err(format!("group {group}, binding {binding} は BindingConfig のどの場所でもありません"));
            }
            continue;
        };
        let read_only_array = |sizes: &[u32]| {
            info.kind == BindingKind::Storage { read_only: true } && info.array_element.is_some_and(|element| sizes.contains(&element.size))
        };
        let (fits, expected) = match name {
            "camera" | "previous_camera" => (info.kind == BindingKind::Uniform && info.size == CAMERA_SIZE, format!("var<uniform> の {CAMERA_SIZE} バイトの struct（Camera）")),
            "instances" | "previous_instances" => (
                read_only_array(&[INSTANCE_2D_SIZE, INSTANCE_3D_SIZE]),
                format!("要素が {INSTANCE_2D_SIZE} バイト（Instance2D）か {INSTANCE_3D_SIZE} バイト（Instance3D）の var<storage, read> の配列"),
            ),
            "instance_order" => (read_only_array(&[4]), "var<storage, read> の array<u32>".to_owned()),
            "texture_rects" => (read_only_array(&[TEXTURE_RECT_SIZE]), format!("要素が {TEXTURE_RECT_SIZE} バイト（TextureRect）の var<storage, read> の配列")),
            "glyph_rects" => (read_only_array(&[GLYPH_RECT_SIZE]), format!("要素が {GLYPH_RECT_SIZE} バイト（GlyphRect）の var<storage, read> の配列")),
            "uniform" => (
                info.kind == BindingKind::Storage { read_only: true } && info.array_element.is_some(),
                "var<storage, read> の配列".to_owned(),
            ),
            "clips" => (read_only_array(&[CLIP_SIZE]), format!("要素が {CLIP_SIZE} バイト（LonasClip）の var<storage, read> の配列（lonas::wgsl::clip を使う）")),
            "instance_clips" => (read_only_array(&[4]), "var<storage, read> の array<u32>（lonas::wgsl::clip を使う）".to_owned()),
            "atlas_texture" | "glyph_atlas_r8" | "glyph_atlas_rgba" | "masks" => (info.kind == BindingKind::Texture2dArray, "texture_2d_array<f32>".to_owned()),
            "atlas_sampler" | "glyph_sampler" | "texture_samplers" => (info.kind == BindingKind::Sampler, "sampler".to_owned()),
            "textures" => (info.kind == BindingKind::Texture2d, "texture_2d<f32>（lonas::wgsl::textures を使う）".to_owned()),
            "texture_info" => (
                info.kind == BindingKind::Uniform && info.size == TEXTURE_INFO_SIZE,
                format!("var<uniform> の {TEXTURE_INFO_SIZE} バイトの array<LonasTextureInfo, 8>（lonas::wgsl::textures を使う）"),
            ),
            _ => unreachable!("BindingConfig の場所 {name} の検査がありません"),
        };

        if !fits {
            return Err(format!("{name}（group {group}, binding {binding}）は {expected} にしてください（lonas::wgsl::STRUCTS を使う）"));
        }
    }

    Ok(())
}

// 2D / 3D・VertexLayout を決めた時に、そのシェーダーで描けるかを調べる（ResourceManager::shader_fits）
// register_shader の検査に通ったシェーダーで、これにも通れば、end_frame でシェーダーの約束事による panic は起きない
pub(crate) fn check_fits(reflection: &ShaderReflection, bindings: &BindingConfig, dimension: Dimension, layout: VertexLayout) -> Result<(), String> {
    let (size, name) = match dimension {
        Dimension::D2 => (INSTANCE_2D_SIZE, "Instance2D"),
        Dimension::D3 => (INSTANCE_3D_SIZE, "Instance3D"),
    };

    for (field, slot) in [("instances", bindings.instances), ("previous_instances", bindings.previous_instances)] {
        let element = reflection.binding(slot.group, slot.binding).and_then(|info| info.array_element);

        if let Some(element) = element
            && element.size != size
        {
            return Err(format!("{field} の要素が {} バイトです。{dimension:?} では {size} バイト（{name}）にしてください", element.size));
        }
    }

    let count = match layout {
        VertexLayout::Position => 1,
        VertexLayout::PositionColor => 2,
        VertexLayout::PositionColorUv => 3,
        VertexLayout::PositionColorUvNormal => 4,
    };

    if let Some(location) = reflection.vertex_inputs.iter().find(|&&location| location >= count) {
        return Err(format!("頂点シェーダーが @location({location}) を読みますが、VertexLayout::{layout:?} にはその要素がありません"));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wgsl::{CAMERA_SIZE, INSTANCE_2D_SIZE, INSTANCE_3D_SIZE, STRUCTS, TEXTURE_RECT_SIZE};

    #[test]
    fn invalid_wgsl_is_rejected_with_location() {
        let message = check_wgsl("fn main( {").unwrap_err().to_string();

        // 行と列の位置が入る
        assert!(message.contains(":1:"), "{message}");

        // 文法は正しいが、型が合わない
        assert!(check_wgsl("fn f() -> f32 { return 1u; }").is_err());
    }

    #[test]
    fn structs_match_gpu_sizes() {
        let source = format!(
            "{STRUCTS}
            @group(0) @binding(0) var<uniform> camera: Camera;
            @group(0) @binding(1) var<storage, read> instances_2d: array<Instance2D>;
            @group(0) @binding(2) var<storage, read> instances_3d: array<Instance3D>;
            @group(0) @binding(3) var<storage, read> texture_rects: array<TextureRect>;"
        );
        let reflection = check_wgsl(&source).unwrap().reflection;
        let element = |binding| reflection.binding(0, binding).unwrap().array_element.unwrap();

        assert_eq!(reflection.binding(0, 0).unwrap().size, CAMERA_SIZE);
        assert_eq!(element(1), ArrayElement { size: INSTANCE_2D_SIZE, stride: INSTANCE_2D_SIZE });
        assert_eq!(element(2), ArrayElement { size: INSTANCE_3D_SIZE, stride: INSTANCE_3D_SIZE });
        assert_eq!(element(3), ArrayElement { size: TEXTURE_RECT_SIZE, stride: TEXTURE_RECT_SIZE });
    }

    #[test]
    fn rust_side_layout_matches_wgsl() {
        use crate::instance::{GpuInstance2D, GpuInstance3D};

        assert_eq!(size_of::<GpuInstance2D>() as u32, INSTANCE_2D_SIZE);
        assert_eq!(size_of::<GpuInstance3D>() as u32, INSTANCE_3D_SIZE);
    }

    #[test]
    fn reflects_fragment_outputs() {
        let single = check_wgsl("@fragment fn fs() -> @location(0) vec4<f32> { return vec4(1.0); }").unwrap().reflection;
        let multiple = check_wgsl(
            "struct Out { @location(0) color: vec4<f32>, @location(1) motion: vec2<f32> }
            @fragment fn fs() -> Out { return Out(vec4(1.0), vec2(0.0)); }",
        )
        .unwrap()
        .reflection;

        assert!(single.writes_fragment_output(0) && !single.writes_fragment_output(1));
        assert!(multiple.writes_fragment_output(1));
    }

    // マスク用のモジュールは、フラグメントの @location(0) を (a, a, a, a) にし、naga の検査を通る
    #[test]
    fn mask_module_splats_alpha() {
        let sources = [
            "@fragment fn fs(@location(0) c: vec4<f32>) -> @location(0) vec4<f32> {
                if (c.x > 0.5) { return vec4(0.2, 0.3, 0.4, 0.5); }
                return c;
            }",
            "struct Out { @location(0) color: vec4<f32>, @location(1) motion: vec2<f32> }
            @fragment fn fs() -> Out { return Out(vec4(0.2, 0.3, 0.4, 0.5), vec2(0.0)); }",
        ];

        let splats = |module: &naga::Module| {
            let function = &module.entry_points[0].function;
            function.expressions.iter().filter(|(_, e)| matches!(e, naga::Expression::Splat { .. })).count()
        };

        // 返す所の数だけ (a, a, a, a) が増える
        for (source, returns) in sources.into_iter().zip([2, 1]) {
            let original = check_wgsl(source).unwrap().module;
            let module = mask_module(&original);
            Validator::new(ValidationFlags::all(), Capabilities::default()).validate(&module).unwrap();
            assert_eq!(splats(&module), splats(&original) + returns, "{source}");
        }
    }

    #[test]
    fn reflects_binding_kinds_and_uniform_array_stride() {
        let source = "
            struct Wave { time: f32, amplitude: f32, offset: vec3<f32> }
            @group(1) @binding(0) var atlas: texture_2d_array<f32>;
            @group(1) @binding(1) var atlas_sampler: sampler;
            @group(2) @binding(0) var<storage, read> uniforms: array<Wave>;
            @group(2) @binding(1) var<storage, read_write> output: array<u32>;";
        let reflection = check_wgsl(source).unwrap().reflection;

        assert_eq!(reflection.binding(1, 0).unwrap().kind, BindingKind::Texture2dArray);
        assert_eq!(reflection.binding(1, 1).unwrap().kind, BindingKind::Sampler);
        assert_eq!(reflection.binding(2, 1).unwrap().kind, BindingKind::Storage { read_only: false });

        let uniforms = reflection.binding(2, 0).unwrap();
        assert_eq!(uniforms.kind, BindingKind::Storage { read_only: true });
        // vec3 の境界（16 バイト）に合わせた詰め物が入る：大きさ 32、間隔 32
        assert_eq!(uniforms.array_element, Some(ArrayElement { size: 32, stride: 32 }));
        assert_eq!(reflection.binding(3, 0), None);
    }
}
