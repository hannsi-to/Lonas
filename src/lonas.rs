// 公開 API の入り口。ユーザーは use lonas::lonas::{...} で使う（examples/test1.rs）

pub use crate::color::Color;
pub use crate::config::{
    AlphaMode, AntiAliasing, Backend, BindingConfig, BindingSlot, Blend, CoordinateSystemConfig, CullMode, FilterMode, Handedness,
    LonasConfig, MemoryCapacity, MemoryConfig, MotionVectorFormat, Origin2D, PresentMode, GlyphAtlasConfig, TaaConfig, TextureAtlasConfig,
};
pub use crate::draw::{Camera2D, Camera3D, CameraId, DrawManager2D, DrawManager3D, DrawView, DrawViewBuilder, ProjectionMode, ViewCameraType};
pub use crate::error::LonasError;
pub use crate::gpu::{DrawManager, ExternalFrame, ExternalImage, GpuContext, MaskDraw, MaskTargetId, SurfaceDraw, SurfaceId};
pub use crate::instance::{Instance2D, Instance3D, Visibility};
pub use crate::math::{Matrix4f, Quaternion, Rect, RoundedRect, Vector2f, Vector3f, Vector4f};
pub use crate::memory::MemoryUpdateType;
pub use crate::object::{Dash, InstanceId, JointType, MAX_CLIP_ROUNDED, Object2D, Object3D, ObjectId, PaintType};
pub use crate::resource::{ResourceConfig, ResourceManager, ShaderId, TextureId};
#[cfg(feature = "text")]
pub use crate::resource::FontId;
#[cfg(feature = "text")]
pub use crate::text::{
    FontFamily, Formatted, GlyphMethod, Hinting, GlyphStyle, LineDecoration, LineHeight, LineKind, NamedColor, Orientation, PlacedGlyph,
    PlacedLine, ResetTarget, Shadow, TextAlign, TextConfig, TextFormat, TextFormatError, TextLayout, TextObject, TextRow,
    TextStyle, TextWrite, YAxis, write_text,
};
pub use crate::vertex::{Vertex, VertexLayout};
pub use crate::wgsl;
