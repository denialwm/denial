use std::error::Error;
use std::ops::Deref;

use smithay::backend::egl::context::{ContextPriority, GlAttributes, PixelFormatRequirements};
use smithay::backend::egl::ffi as egl_ffi;
use smithay::backend::egl::{EGLContext, EGLDisplay, Error as EglError};
use tracing::{info, warn};

const PREFERRED_GLES_VERSION: (u8, u8) = (3, 2);
const FALLBACK_GLES_VERSION: (u8, u8) = (3, 0);
const EGL_CONTEXT_RELEASE_BEHAVIOR_KHR: egl_ffi::EGLint = 0x2097;
const EGL_CONTEXT_RELEASE_BEHAVIOR_NONE_KHR: egl_ffi::EGLint = 0;

fn attributes(version: (u8, u8)) -> GlAttributes {
    GlAttributes {
        version,
        profile: None,
        debug: false,
        vsync: false,
    }
}

fn pixel_format_requirements() -> PixelFormatRequirements {
    PixelFormatRequirements {
        hardware_accelerated: Some(true),
        color_bits: Some(24),
        float_color_buffer: false,
        alpha_bits: None,
        depth_bits: None,
        stencil_bits: None,
        multisampling: Some(0),
    }
}

fn create_preferred_context(
    role: &'static str,
    mut create: impl FnMut(GlAttributes, PixelFormatRequirements) -> Result<EGLContext, EglError>,
) -> Result<EGLContext, Box<dyn Error>> {
    match create(
        attributes(PREFERRED_GLES_VERSION),
        pixel_format_requirements(),
    ) {
        Ok(context) => {
            info!(role, version = "3.2", "created hardware GLES context");
            return Ok(context);
        }
        Err(error) => {
            warn!(
                role,
                %error,
                "could not create GLES 3.2 context; falling back to GLES 3.0"
            );
        }
    }

    create(
        attributes(FALLBACK_GLES_VERSION),
        pixel_format_requirements(),
    )
    .inspect(|_context| {
        info!(role, version = "3.0", "created hardware GLES context");
    })
    .map_err(|error| {
        format!("could not create {role} GLES 3.2 or GLES 3.0 context: {error}").into()
    })
}

pub fn create_render_context(display: &EGLDisplay) -> Result<EGLContext, Box<dyn Error>> {
    create_preferred_context("compositor", |attributes, requirements| {
        EGLContext::new_with_config_and_priority(
            display,
            attributes,
            requirements,
            ContextPriority::High,
        )
    })
}

pub fn create_screencopy_context(shared: &EGLContext) -> Result<EGLContext, Box<dyn Error>> {
    create_preferred_context("screencopy", |attributes, requirements| {
        EGLContext::new_shared_with_config_and_priority(
            shared.display(),
            shared,
            attributes,
            requirements,
            // Capture reads buffers the compositor draws into next, so the
            // kernel makes the next frame wait for the capture job. At a
            // lower priority a client that keeps the GPU busy starves that
            // job and composition stops with it.
            ContextPriority::High,
        )
    })
}

pub struct SharedEglContext {
    context: EGLContext,
    display: EGLDisplay,
    raw: egl_ffi::egl::types::EGLContext,
}

// SAFETY: this wrapper has the same threading contract as Smithay's
// EGLContext: it may move between threads only while it is not current.
unsafe impl Send for SharedEglContext {}

impl Deref for SharedEglContext {
    type Target = EGLContext;

    fn deref(&self) -> &Self::Target {
        &self.context
    }
}

impl Drop for SharedEglContext {
    fn drop(&mut self) {
        // The Smithay wrapper is externally managed, so this owner must both
        // unbind and destroy the raw context before its display reference dies.
        let _ = self.context.unbind();
        // SAFETY: `raw` was created on `display`, is owned exactly once by this
        // wrapper, and has been unbound from the current thread above.
        unsafe {
            egl_ffi::egl::DestroyContext(**self.display.get_display_handle(), self.raw);
        }
    }
}

/// Deferred shared GLES context that postpones `eglCreateContext` until a
/// GLES path actually needs to bind it, allowing pure-Vulkan Stagecraft
/// sessions to run and shut down with zero EGL contexts created.
pub struct LazySharedEglContext {
    role: &'static str,
    display: EGLDisplay,
    config: egl_ffi::egl::types::EGLConfig,
    share_context: egl_ffi::egl::types::EGLContext,
    context: Option<SharedEglContext>,
}

// SAFETY: `display`, `config`, and `share_context` are immutable handles from
// the compositor's live root EGL context, and `context` follows
// `SharedEglContext`'s Send contract (moves between threads only while unbound).
unsafe impl Send for LazySharedEglContext {}

impl LazySharedEglContext {
    /// Captures the share-group handles without calling `eglCreateContext`.
    pub fn new_deferred(role: &'static str, shared: &EGLContext) -> Self {
        Self {
            role,
            display: shared.display().clone(),
            config: shared.config_id(),
            share_context: shared.get_context_handle(),
            context: None,
        }
    }

    /// Returns the EGL display without realizing the underlying GLES context.
    pub fn display(&self) -> &EGLDisplay {
        &self.display
    }

    /// Whether `eglCreateContext` has already been invoked for this slot.
    pub fn is_created(&self) -> bool {
        self.context.is_some()
    }

    /// Whether this context has been created and is currently bound on this thread.
    pub fn is_current(&self) -> bool {
        self.context.as_ref().is_some_and(|ctx| ctx.is_current())
    }

    /// Returns the created context, if it has already been realized.
    pub fn get(&self) -> Option<&SharedEglContext> {
        self.context.as_ref()
    }

    /// Realizes the shared GLES context on first use and returns a reference to it.
    pub fn get_or_create(&mut self) -> Result<&SharedEglContext, Box<dyn Error>> {
        if self.context.is_none() {
            // SAFETY: `display`, `config`, and `share_context` were captured from
            // the live compositor root EGLContext, which outlives this wrapper.
            let created = unsafe {
                create_shared_context_raw(self.role, &self.display, self.config, self.share_context)
            }?;
            self.context = Some(created);
        }
        Ok(self.context.as_ref().expect("just created"))
    }
}

fn supports(display: &EGLDisplay, extension: &str) -> bool {
    display
        .extensions()
        .iter()
        .any(|candidate| candidate == extension)
}

unsafe fn create_shared_version_raw(
    display: &EGLDisplay,
    config: egl_ffi::egl::types::EGLConfig,
    share_context: egl_ffi::egl::types::EGLContext,
    version: (u8, u8),
) -> Result<SharedEglContext, Box<dyn Error>> {
    let display = display.clone();
    let mut attributes = Vec::<egl_ffi::EGLint>::with_capacity(13);
    if supports(&display, "EGL_IMG_context_priority") {
        attributes.push(egl_ffi::egl::CONTEXT_PRIORITY_LEVEL_IMG as egl_ffi::EGLint);
        attributes.push(egl_ffi::egl::CONTEXT_PRIORITY_HIGH_IMG as egl_ffi::EGLint);
    }
    // The reset-notification strategy must match across Mesa share groups.
    // Smithay creates the compositor/root context with EGL's default strategy,
    // so requesting LOSE_CONTEXT_ON_RESET only for this child makes
    // eglCreateContext fail with EGL_BAD_MATCH. Leave the attribute unset and
    // inherit the root context's compatible default.
    if supports(&display, "EGL_KHR_context_flush_control") {
        // Flutter explicitly publishes every completed frame with glFlush
        // before exporting its native fence. The EGL default would flush the
        // same context again whenever clear_current unbinds it.
        attributes.push(EGL_CONTEXT_RELEASE_BEHAVIOR_KHR);
        attributes.push(EGL_CONTEXT_RELEASE_BEHAVIOR_NONE_KHR);
    }
    attributes.push(egl_ffi::egl::CONTEXT_MAJOR_VERSION as egl_ffi::EGLint);
    attributes.push(egl_ffi::EGLint::from(version.0));
    attributes.push(egl_ffi::egl::CONTEXT_MINOR_VERSION as egl_ffi::EGLint);
    attributes.push(egl_ffi::EGLint::from(version.1));
    attributes.push(egl_ffi::egl::NONE as egl_ffi::EGLint);

    // SAFETY: Smithay loaded EGL for this live display, and binding the GLES
    // API changes only this thread's context-creation API.
    let bound = unsafe { egl_ffi::egl::BindAPI(egl_ffi::egl::OPENGL_ES_API) };
    if bound == egl_ffi::egl::FALSE {
        // SAFETY: eglGetError reads and clears this thread's EGL error state.
        let error = unsafe { egl_ffi::egl::GetError() };
        return Err(format!("eglBindAPI(EGL_OPENGL_ES_API) failed: 0x{error:x}").into());
    }

    let display_handle = display.get_display_handle();
    let raw_display = **display_handle;
    // SAFETY: the display/config/share handles all belong to the live
    // compositor EGL context, and `attributes` is terminated by EGL_NONE.
    let raw = unsafe {
        egl_ffi::egl::CreateContext(raw_display, config, share_context, attributes.as_ptr())
    };
    if raw == egl_ffi::egl::NO_CONTEXT {
        // SAFETY: eglGetError reads and clears this thread's EGL error state.
        let error = unsafe { egl_ffi::egl::GetError() };
        return Err(format!(
            "eglCreateContext for GLES {}.{} failed: 0x{error:x}",
            version.0, version.1
        )
        .into());
    }

    // SAFETY: the three handles remain valid for the returned owner's
    // lifetime. SharedEglContext destroys `raw`; Smithay is told that the
    // wrapped context is externally managed and therefore will not destroy it.
    let context = match unsafe { EGLContext::from_raw(raw_display, config, raw) } {
        Ok(context) => context,
        Err(error) => {
            // SAFETY: wrapping failed before ownership could escape; destroy
            // the context exactly once on the display that created it.
            unsafe {
                egl_ffi::egl::DestroyContext(raw_display, raw);
            }
            return Err(format!("could not wrap the shared EGL context: {error}").into());
        }
    };
    Ok(SharedEglContext {
        context,
        display,
        raw,
    })
}

unsafe fn create_shared_context_raw(
    role: &'static str,
    display: &EGLDisplay,
    config: egl_ffi::egl::types::EGLConfig,
    share_context: egl_ffi::egl::types::EGLContext,
) -> Result<SharedEglContext, Box<dyn Error>> {
    let no_implicit_flush = supports(display, "EGL_KHR_context_flush_control");
    if !no_implicit_flush {
        warn!(
            role,
            "EGL_KHR_context_flush_control unavailable; Flutter context unbinds may flush"
        );
    }

    match unsafe {
        create_shared_version_raw(display, config, share_context, PREFERRED_GLES_VERSION)
    } {
        Ok(context) => {
            info!(
                role,
                version = "3.2",
                no_implicit_flush,
                "created hardware shared GLES context"
            );
            Ok(context)
        }
        Err(error) => {
            warn!(
                role,
                %error,
                "could not create shared GLES 3.2 context; falling back to GLES 3.0"
            );
            unsafe {
                create_shared_version_raw(display, config, share_context, FALLBACK_GLES_VERSION)
            }
            .inspect(|_context| {
                info!(
                    role,
                    version = "3.0",
                    no_implicit_flush,
                    "created hardware shared GLES context"
                );
            })
            .map_err(|fallback| {
                format!(
                    "could not create {role} shared GLES 3.2 ({error}) or GLES 3.0 ({fallback})"
                )
                .into()
            })
        }
    }
}

pub fn create_shared_context(
    role: &'static str,
    shared: &EGLContext,
) -> Result<SharedEglContext, Box<dyn Error>> {
    // SAFETY: `shared` is a live EGLContext whose display, config, and handle
    // remain valid for the duration of this call.
    unsafe {
        create_shared_context_raw(
            role,
            shared.display(),
            shared.config_id(),
            shared.get_context_handle(),
        )
    }
}

#[cfg(test)]
#[path = "egl_context/tests.rs"]
mod tests;
