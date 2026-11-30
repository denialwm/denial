//! Direct scanout, block 2 (`docs/direct_scanout_plan.md`): lists each
//! output's planes once, and tries each new arrangement Stagecraft observed
//! (`denial_stagecraft::plane_candidates`) with `TEST_ONLY`, which never
//! changes what the display shows. Logs only.
use super::*;
use crate::{AtomicCommitFlags, ControlDevice, DrmDeviceFd, RawResourceHandle};
use denial_stagecraft::plane_candidates::{self, Cover, PlaneBuffer};
use smithay::backend::allocator::{Buffer as _, Format};
use smithay::backend::drm::PlaneInfo;
use smithay::reexports::drm::control::{atomic::AtomicModeReq, plane};

/// Arrangements tried, kept so each is tried and logged once.
const TRIED: usize = 256;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Shape {
    overlay: bool,
    format: Format,
    size: (u32, u32),
    source: [u32; 4],
    target: [i32; 4],
}

impl Shape {
    fn of(buffer: &PlaneBuffer, overlay: bool) -> Self {
        Self {
            overlay,
            format: buffer.dmabuf.format(),
            size: (buffer.dmabuf.width(), buffer.dmabuf.height()),
            source: buffer.source.map(f32::to_bits),
            target: buffer.target,
        }
    }
}

#[derive(Default)]
pub(super) struct PlaneProbe {
    /// The last arrangement serial tried.
    seen: u64,
    tried: Vec<Shape>,
}

impl PlaneProbe {
    pub(super) fn new(scanout: &Scanout) -> Self {
        if denial_core::environment::planes() == denial_core::environment::Planes::Observe {
            list_planes(scanout);
        }
        Self::default()
    }

    /// Tries the arrangement `view` last observed, when it is new.
    pub(super) fn check(&mut self, scanout: &Scanout, view: RenderViewId) {
        if denial_core::environment::planes() != denial_core::environment::Planes::Observe {
            return;
        }
        let Some((serial, observed)) = plane_candidates::changed(view.get(), self.seen) else {
            return;
        };
        self.seen = serial;
        let planes = scanout.surface.planes();
        if let Cover::Buffer { buffer, .. } = &observed.cover {
            let primary = planes
                .primary
                .iter()
                .find(|info| info.handle == scanout.surface.plane());
            if let Some(primary) = primary
                && self.first(Shape::of(buffer, false))
            {
                let result = try_aligned(scanout, primary, buffer);
                report(scanout, "primary", buffer, &result);
            }
        }
        for video in &observed.videos {
            if !self.first(Shape::of(&video.buffer, true)) {
                continue;
            }
            let mut result = Err(format!(
                "no overlay plane takes {:?} {:?}",
                video.buffer.fourcc(),
                video.buffer.modifier()
            ));
            for overlay in &planes.overlay {
                result = try_aligned(scanout, overlay, &video.buffer);
                if result.is_ok() {
                    break;
                }
            }
            report(scanout, "overlay", &video.buffer, &result);
        }
    }

    /// Whether `shape` was not tried before; remembers it.
    fn first(&mut self, shape: Shape) -> bool {
        if self.tried.contains(&shape) {
            return false;
        }
        if self.tried.len() == TRIED {
            self.tried.clear();
        }
        self.tried.push(shape);
        true
    }
}

/// Tries `buffer` on `info`'s plane, and when the display refuses a source
/// off whole even pixels, again with the even pixels inside it (YUV planes
/// often need them): whether it was moved, and the plane's handle.
fn try_aligned(
    scanout: &Scanout,
    info: &PlaneInfo,
    buffer: &PlaneBuffer,
) -> Result<(bool, u32), String> {
    let error = match try_on(scanout, info, buffer) {
        Ok(handle) => return Ok((false, handle)),
        Err(error) => error,
    };
    let even_in = |value: f32| ((value / 2.0).ceil() * 2.0);
    let even_out = |value: f32| ((value / 2.0).floor() * 2.0);
    let [l, t, r, b] = buffer.source;
    let source = [even_in(l), even_in(t), even_out(r), even_out(b)];
    if source == buffer.source || source[0] >= source[2] || source[1] >= source[3] {
        return Err(error);
    }
    let aligned = PlaneBuffer {
        source,
        ..buffer.clone()
    };
    try_on(scanout, info, &aligned)
        .map(|handle| (true, handle))
        .map_err(|_| error)
}

fn report(
    scanout: &Scanout,
    plane: &str,
    buffer: &PlaneBuffer,
    result: &Result<(bool, u32), String>,
) {
    match result {
        Ok((false, handle)) => info!(
            output = scanout.output.name,
            plane, handle, "planes: TEST_ONLY accepts {buffer}"
        ),
        Ok((true, handle)) => info!(
            output = scanout.output.name,
            plane, handle, "planes: TEST_ONLY accepts {buffer} only on whole even source pixels"
        ),
        Err(error) => info!(
            output = scanout.output.name,
            plane, %error, "planes: TEST_ONLY refuses {buffer}"
        ),
    }
}

/// Tries `buffer` alone on `info`'s plane with `TEST_ONLY`: the plane's
/// handle when the display accepts it.
fn try_on(scanout: &Scanout, info: &PlaneInfo, buffer: &PlaneBuffer) -> Result<u32, String> {
    if !info.formats.contains(&buffer.dmabuf.format()) {
        return Err("the plane does not list the format and modifier".into());
    }
    let fd = scanout.surface.device_fd();
    let framebuffer = crate::kms_state::framebuffer_from_prime_dmabuf(fd, &buffer.dmabuf)
        .map_err(|error| format!("no framebuffer: {error}"))?;
    let fixed = |value: f32| (f64::from(value) * 65536.0).round() as u64;
    let [l, t, r, b] = buffer.source;
    let [x0, y0, x1, y1] = buffer.target;
    let values = [
        ("FB_ID", u64::from(u32::from(framebuffer.handle()))),
        ("CRTC_ID", u64::from(u32::from(scanout.output.crtc))),
        ("SRC_X", fixed(l)),
        ("SRC_Y", fixed(t)),
        ("SRC_W", fixed(r - l)),
        ("SRC_H", fixed(b - t)),
        ("CRTC_X", i64::from(x0) as u64),
        ("CRTC_Y", i64::from(y0) as u64),
        ("CRTC_W", (x1 - x0) as u64),
        ("CRTC_H", (y1 - y0) as u64),
    ];
    let object: RawResourceHandle = info.handle.into();
    let mut request = AtomicModeReq::new();
    for (name, value) in values {
        let property = crate::kms_state::named_property(fd, info.handle, name)
            .map_err(|error| error.to_string())?;
        request.add_raw_property(object, property, value);
    }
    fd.atomic_commit(AtomicCommitFlags::TEST_ONLY, request)
        .map_err(|error| error.to_string())?;
    Ok(u32::from(info.handle))
}

/// Logs the planes `scanout`'s CRTC can use, once per output name.
fn list_planes(scanout: &Scanout) {
    static LISTED: Mutex<Vec<String>> = Mutex::new(Vec::new());
    {
        let mut listed = LISTED.lock().unwrap_or_else(PoisonError::into_inner);
        if listed.contains(&scanout.output.name) {
            return;
        }
        listed.push(scanout.output.name.clone());
    }
    let fd = scanout.surface.device_fd();
    let planes = scanout.surface.planes();
    let kinds = [
        ("primary", &planes.primary),
        ("cursor", &planes.cursor),
        ("overlay", &planes.overlay),
    ];
    for (kind, infos) in kinds {
        for info in infos {
            let mut fourccs = Vec::new();
            let mut modifiers = Vec::new();
            for format in info.formats.iter() {
                if !fourccs.contains(&format.code) {
                    fourccs.push(format.code);
                }
                if !modifiers.contains(&format.modifier) {
                    modifiers.push(format.modifier);
                }
            }
            info!(
                output = scanout.output.name,
                kind,
                plane = u32::from(info.handle),
                in_use = info.handle == scanout.surface.plane(),
                zpos = ?info.zpos,
                fourccs = ?fourccs,
                modifiers = ?modifiers,
                properties = %properties(fd, info.handle),
                "planes: inventory"
            );
        }
    }
}

fn properties(fd: &DrmDeviceFd, plane: plane::Handle) -> String {
    let Ok(properties) = fd.get_properties(plane) else {
        return "unreadable".into();
    };
    let (handles, _) = properties.as_props_and_values();
    let mut names = Vec::new();
    for &handle in handles {
        if let Ok(info) = fd.get_property(handle)
            && let Ok(name) = info.name().to_str()
        {
            names.push(name.to_owned());
        }
    }
    names.join(" ")
}
