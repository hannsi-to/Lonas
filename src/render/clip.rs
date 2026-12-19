// 切り取り（§10 切り取り）：物ごとの切り取りの表と、四角の切り取り（set_scissor_rect）の範囲

use std::collections::{HashMap, HashSet};

use bytemuck::{Pod, Zeroable};

use crate::draw::{CameraFrame, DrawCommand};
use crate::gpu::MaskTargetId;
use crate::math::Rect;
use crate::object::ObjectId;

// マスクなし（WGSL の LonasClip::mask_layer）
const NO_MASK: u32 = u32::MAX;

// WGSL の LonasClipRounded（32 バイト）
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Pod, Zeroable)]
struct GpuRounded {
    rect: [f32; 4],
    radii: [f32; 4],
}

// WGSL の LonasClip（176 バイト）
#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
pub(crate) struct GpuClip {
    pixel_to_world: [f32; 4],
    origin: [f32; 4],
    rounded: [GpuRounded; 4],
    rounded_count: u32,
    mask_layer: u32,
    mask_invert: u32,
    _pad: u32,
}

const _: () = assert!(size_of::<GpuClip>() == crate::wgsl::CLIP_SIZE as usize);

impl Default for GpuClip {
    // 番号 0：切り取りなし
    fn default() -> Self {
        Self { mask_layer: NO_MASK, ..Zeroable::zeroed() }
    }
}

// 描くパスが使えるマスク
pub(crate) enum MaskSource<'a> {
    // そのサーフェスのマスクの番号 → レイヤー
    Surface(&'a HashMap<MaskTargetId, u32>),
    // マスクに描くパス。マスクは使えない
    MaskPass,
    // 画面の外の色の絵に描くパス。マスクは使えない（§10 色の絵）
    ColorTarget,
}

// 描画コマンドごとの切り取りの表の番号と、表
pub(crate) fn build_clips(
    commands: &[&DrawCommand],
    cameras: &[Option<CameraFrame>],
    camera_slots: &[u32],
    masks: &MaskSource<'_>,
    warned: &mut HashSet<(ObjectId, &'static str)>,
) -> (Vec<u32>, Vec<GpuClip>) {
    let mut table = vec![GpuClip::default()];
    let mut indices = Vec::with_capacity(commands.len());

    for (index, command) in commands.iter().enumerate() {
        let clip = &command.clip;
        let mask = clip.mask.and_then(|(id, invert)| {
            let layer = match masks {
                MaskSource::Surface(layers) => layers.get(&id).copied(),
                MaskSource::MaskPass | MaskSource::ColorTarget => None,
            };

            if layer.is_none() && warned.insert((command.object, "mask")) {
                match masks {
                    MaskSource::MaskPass => log::warn!("マスクに描く Object の mask() は使いません"),
                    MaskSource::ColorTarget => log::warn!("色の絵に描く Object の mask() は使いません"),
                    MaskSource::Surface(_) => log::warn!("mask() のマスクが、描くサーフェスのものでないか、消されています。マスクなしで描きます"),
                }
            }

            layer.map(|layer| (layer, invert))
        });
        let frame = cameras.get(camera_slots[index] as usize).and_then(Option::as_ref);

        let (Some(frame), true) = (frame, clip.rounded_count > 0 || mask.is_some()) else {
            indices.push(0);
            continue;
        };
        let Some(transform) = PixelTransform::of(frame) else {
            indices.push(0);
            continue;
        };
        let mut rounded = [GpuRounded::default(); 4];

        for (gpu, rect) in rounded.iter_mut().zip(clip.rounded()) {
            let r = rect.rect;
            *gpu = GpuRounded { rect: [r.x, r.y, r.right(), r.bottom()], radii: rect.radii };
        }

        indices.push(table.len() as u32);
        table.push(GpuClip {
            pixel_to_world: transform.pixel_to_world,
            origin: [transform.origin[0], transform.origin[1], transform.pixels_per_unit, 0.0],
            rounded,
            rounded_count: clip.rounded_count as u32,
            mask_layer: mask.map_or(NO_MASK, |(layer, _)| layer),
            mask_invert: mask.is_some_and(|(_, invert)| invert) as u32,
            _pad: 0,
        });
    }

    (indices, table)
}

// カメラの座標と描画先の画素の変換（2D の正射影）。画素は左上が原点で y が下向き
struct PixelTransform {
    // カメラの座標 → 画素：pixel = m * world + t
    m: [[f32; 2]; 2],
    t: [f32; 2],
    pixel_to_world: [f32; 4],
    origin: [f32; 2],
    pixels_per_unit: f32,
}

impl PixelTransform {
    fn of(frame: &CameraFrame) -> Option<Self> {
        // 列優先の 4×4。z は 2D の画面上の位置に効かない
        let vp = &frame.camera.view_projection_no_jitter;
        let [width, height] = frame.camera.viewport_size;
        let (hw, hh) = (width / 2.0, height / 2.0);
        let m = [[vp[0] * hw, vp[4] * hw], [-vp[1] * hh, -vp[5] * hh]];
        let t = [(vp[12] + 1.0) * hw, (1.0 - vp[13]) * hh];
        let det = m[0][0] * m[1][1] - m[0][1] * m[1][0];

        if !det.is_finite() || det.abs() < 1e-12 {
            return None;
        }

        // 逆の行列（画素 → カメラの座標）
        let inverse = [[m[1][1] / det, -m[0][1] / det], [-m[1][0] / det, m[0][0] / det]];
        let origin = [-(inverse[0][0] * t[0] + inverse[0][1] * t[1]), -(inverse[1][0] * t[0] + inverse[1][1] * t[1])];

        Some(Self {
            m,
            t,
            // world = xy * pixel.x + zw * pixel.y + origin
            pixel_to_world: [inverse[0][0], inverse[1][0], inverse[0][1], inverse[1][1]],
            origin,
            pixels_per_unit: det.abs().sqrt(),
        })
    }

    fn to_pixel(&self, x: f32, y: f32) -> [f32; 2] {
        [self.m[0][0] * x + self.m[0][1] * y + self.t[0], self.m[1][0] * x + self.m[1][1] * y + self.t[1]]
    }
}

// 四角を画素に直し、描画先に収めた範囲（x, y, 幅, 高さ）。カメラが回っていれば囲む四角。空なら幅か高さが 0
pub(crate) fn scissor(rect: Rect, frame: Option<&CameraFrame>, target: (u32, u32)) -> [u32; 4] {
    let Some(transform) = frame.and_then(PixelTransform::of) else { return [0; 4] };
    let corners = [(rect.x, rect.y), (rect.right(), rect.y), (rect.x, rect.bottom()), (rect.right(), rect.bottom())].map(|(x, y)| transform.to_pixel(x, y));
    let min = |axis: usize| corners.iter().map(|c| c[axis]).fold(f32::INFINITY, f32::min);
    let max = |axis: usize| corners.iter().map(|c| c[axis]).fold(f32::NEG_INFINITY, f32::max);
    // 画素の中心が四角の中にある画素を描く
    let clamp = |value: f32, limit: u32| if value.is_nan() { 0 } else { value.round().clamp(0.0, limit as f32) as u32 };
    let (left, top) = (clamp(min(0), target.0), clamp(min(1), target.1));
    let (right, bottom) = (clamp(max(0), target.0), clamp(max(1), target.1));

    [left, top, right.saturating_sub(left), bottom.saturating_sub(top)]
}
