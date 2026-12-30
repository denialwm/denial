//! Flutter EGL renderer, external textures, and output projection.

use super::*;

#[path = "renderer/gl.rs"]
mod gl_resources;
#[path = "renderer/gpu_timing.rs"]
mod gpu_timing;
#[path = "renderer/output_projection.rs"]
mod output_projection;
#[path = "renderer/rotation_layers.rs"]
mod rotation_layers;
#[path = "renderer/texture.rs"]
mod texture;

#[path = "renderer/native_window.rs"]
pub(super) mod native_window;
#[path = "renderer/native_window_gl.rs"]
pub(super) mod native_window_gl;

use gl_resources::{
    ContextBinding, Conversion, CopyColor, CopyState, GlApi, GlTarget, ShaderBlit, copy_to_scanout,
    create_external_shader_blit, create_look_texture, create_shader_blit, delete_look_texture,
    destroy_depth_stencils, destroy_shader_blit, destroy_targets, render_view,
    replace_desktop_look,
};
use gpu_timing::GpuTimingState;
pub(crate) use output_projection::{OutputGeometryTransition, OutputRotationAdvance};
pub(super) use output_projection::{RuntimeRenderOutput, shortest_rotation_delta};
pub(super) use rotation_layers::{ROTATION_HOLD_LIMIT, ROTATION_LIMIT};
pub(super) use texture::FlutterGlHandler;
pub use texture::SampledBufferHoldBatch;
pub(crate) use texture::client_formats;
pub(crate) use texture::{
    BufferDamage, ExternalTextureFrame, FrameVisibility, ShmSnapshotPool, ShmTextureFrame,
    SyncedWaylandScene,
};
