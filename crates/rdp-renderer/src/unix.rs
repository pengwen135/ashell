//! Native handoff only. No raw pointers cross the UI/worker message queue.
use super::{dimensions, guard, hardware, instance, w, Error, Gpu, Result, Screen, BACKEND};
#[cfg(test)]
use std::sync::Arc;
#[cfg(target_os = "linux")]
use w::rwh::{WaylandDisplayHandle, WaylandWindowHandle, XlibDisplayHandle, XlibWindowHandle};

/// Prepare on a worker, then dispatch to the owner of the native child.
/// One factory may bind multiple independent children.
#[derive(Clone)]
pub struct SurfaceFactory(w::Instance);

/// A single, unconfigured surface. Keep the host's native lifetime pin until
/// this value (or the future consuming it, or the resulting Screen) is dropped.
/// Never destroy the child on cancellation until the worker acknowledges drop.
pub struct BoundSurface {
    surface: w::Surface<'static>,
    instance: w::Instance,
}

impl SurfaceFactory {
    pub fn new() -> Result<Self> {
        instance().map(Self)
    }

    /// Bind a dedicated Xlib child on the owning GTK thread.
    ///
    /// # Safety
    /// The host must validate the live Display, screen and child XID together.
    /// Use a thread-safe Xlib connection with threading initialized before
    /// first Xlib use. No other renderer may use this child. Keep the display
    /// and child alive through worker shutdown and surface drop, including
    /// failed/cancelled opens. Only use native host handles, never IPC data.
    #[cfg(target_os = "linux")]
    pub unsafe fn bind_xlib(
        &self,
        display: XlibDisplayHandle,
        child: XlibWindowHandle,
    ) -> Result<BoundSurface> {
        let target = xlib_target(display, child)?;
        // SAFETY: the host guarantees the paired handles and their lifetime.
        unsafe { self.bind(target) }
    }

    /// Bind a dedicated Wayland child on the owning GTK thread.
    ///
    /// # Safety
    /// The host must validate the live wl_display and its own distinct child
    /// wl_surface, not a GTK-owned drawing surface. Keep event dispatch alive,
    /// serialize scale/viewport changes with presentation (which commits the
    /// surface), and reserve all buffer attachment for wgpu. Keep both alive
    /// until surface drop on every path. Never use pointers supplied by IPC.
    #[cfg(target_os = "linux")]
    pub unsafe fn bind_wayland(
        &self,
        display: WaylandDisplayHandle,
        child: WaylandWindowHandle,
    ) -> Result<BoundSurface> {
        let target = wayland_target(display, child)?;
        // SAFETY: the host owns this display and exclusive child as a pair.
        unsafe { self.bind(target) }
    }

    /// Bind the host's dedicated CAMetalLayer on the AppKit main thread.
    ///
    /// # Safety
    /// Pass only a retained, initialized CAMetalLayer verified by the host,
    /// never an NSView, generic CALayer or IPC value. Reserve the layer for
    /// wgpu. Serialize UI layout with renderer configuration, keep the view
    /// and layer alive through all outstanding work and surface destruction,
    /// then detach and release them on the main thread.
    #[cfg(target_os = "macos")]
    pub unsafe fn bind_metal(
        &self,
        layer: std::ptr::NonNull<std::ffi::c_void>,
    ) -> Result<BoundSurface> {
        // SAFETY: the host validated and pinned the actual CAMetalLayer.
        unsafe { self.bind(w::SurfaceTargetUnsafe::CoreAnimationLayer(layer.as_ptr())) }
    }

    unsafe fn bind(&self, target: w::SurfaceTargetUnsafe) -> Result<BoundSurface> {
        guard(Error::Surface, || {
            // SAFETY: only the typed UI entry points above can reach this
            // call. 'static expresses the external pin, not ownership by Rust.
            let surface =
                unsafe { self.0.create_surface_unsafe(target) }.map_err(|_| Error::Surface)?;
            Ok(BoundSurface {
                surface,
                instance: self.0.clone(),
            })
        })
    }
}

#[cfg(target_os = "linux")]
fn xlib_target(
    display: XlibDisplayHandle,
    child: XlibWindowHandle,
) -> Result<w::SurfaceTargetUnsafe> {
    if display.display.is_none()
        || display.screen < 0
        || child.window == 0
        || u32::try_from(child.window).is_err()
    {
        return Err(Error::Surface);
    }
    Ok(w::SurfaceTargetUnsafe::RawHandle {
        raw_display_handle: display.into(),
        raw_window_handle: child.into(),
    })
}

#[cfg(target_os = "linux")]
fn wayland_target(
    display: WaylandDisplayHandle,
    child: WaylandWindowHandle,
) -> Result<w::SurfaceTargetUnsafe> {
    if display.display == child.surface {
        return Err(Error::Surface);
    }
    Ok(w::SurfaceTargetUnsafe::RawHandle {
        raw_display_handle: display.into(),
        raw_window_handle: child.into(),
    })
}

fn configuration(
    caps: &w::SurfaceCapabilities,
    (width, height): (u32, u32),
    renderable: impl Fn(w::TextureFormat) -> bool,
) -> Result<w::SurfaceConfiguration> {
    let usage = w::TextureUsages::RENDER_ATTACHMENT;
    if !caps.usages.contains(usage) || !caps.present_modes.contains(&w::PresentMode::Fifo) {
        return Err(Error::Surface);
    }
    // The shader samples encoded desktop RGB. An sRGB attachment would
    // convert these values a second time.
    let format = caps
        .formats
        .iter()
        .copied()
        .find(|&format| {
            matches!(
                format,
                w::TextureFormat::Bgra8Unorm | w::TextureFormat::Rgba8Unorm
            ) && renderable(format)
        })
        .ok_or(Error::Surface)?;
    let alpha_mode = [
        w::CompositeAlphaMode::Opaque,
        w::CompositeAlphaMode::Inherit,
    ]
    .into_iter()
    .find(|mode| caps.alpha_modes.contains(mode))
    .ok_or(Error::Surface)?;
    Ok(w::SurfaceConfiguration {
        usage,
        format,
        width,
        height,
        alpha_mode,
        present_mode: w::PresentMode::Fifo,
        desired_maximum_frame_latency: 2,
        view_formats: vec![],
    })
}

fn renderable(adapter: &w::Adapter, format: w::TextureFormat) -> bool {
    let features = adapter.get_texture_format_features(format);
    features
        .allowed_usages
        .contains(w::TextureUsages::RENDER_ATTACHMENT)
        && features
            .flags
            .contains(w::TextureFormatFeatureFlags::BLENDABLE)
}

// This renderer uses no compute or storage buffers. Don't exclude otherwise
// usable hardware over the default compute limits. Keep the original 2D cap.
pub(super) fn required_limits(available: w::Limits) -> w::Limits {
    let side = available
        .max_texture_dimension_2d
        .min(w::Limits::default().max_texture_dimension_2d);
    w::Limits {
        max_texture_dimension_2d: side,
        ..w::Limits::downlevel_defaults().using_alignment(available)
    }
}

fn candidate(adapter: &w::Adapter) -> Result<()> {
    let info = adapter.get_info();
    hardware(info.backend, info.device_type)?;
    let rgba = adapter.get_texture_format_features(w::TextureFormat::Rgba8Unorm);
    if !rgba
        .allowed_usages
        .contains(w::TextureUsages::COPY_DST | w::TextureUsages::TEXTURE_BINDING)
        || !rgba
            .flags
            .contains(w::TextureFormatFeatureFlags::FILTERABLE)
    {
        return Err(Error::Device);
    }
    Ok(())
}

impl BoundSurface {
    /// Consume on a render worker. Both sizes are physical pixels. Enumerate
    /// against this surface, including on rebuild. Return a fresh screen that
    /// requires a full frame. Never wait on a UI thread or session lock.
    pub async fn open(self, target: (u32, u32), source: (u32, u32)) -> Result<Screen> {
        let limit = w::Limits::default().max_texture_dimension_2d;
        dimensions(target, limit)?;
        dimensions(source, limit)?;
        let adapters = guard(Error::Adapter, || {
            Ok(self.instance.enumerate_adapters(BACKEND.into()))
        })?;
        let mut failure = Error::Adapter;
        for adapter in adapters {
            let config = guard(Error::Surface, || {
                candidate(&adapter)?;
                let side = required_limits(adapter.limits()).max_texture_dimension_2d;
                dimensions(target, side)?;
                dimensions(source, side)?;
                if !adapter.is_surface_supported(&self.surface) {
                    return Err(Error::Surface);
                }
                configuration(&self.surface.get_capabilities(&adapter), target, |f| {
                    renderable(&adapter, f)
                })
            });
            let config = match config {
                Ok(value) => value,
                Err(Error::Adapter) => continue,
                Err(error) => {
                    if failure != Error::Device {
                        failure = error;
                    }
                    continue;
                }
            };
            let Ok(gpu) = Gpu::connect(adapter).await else {
                failure = Error::Device;
                continue;
            };
            // A failed configure may already have changed the native surface.
            // Retire that binding rather than reusing a half-configured object.
            return gpu.attach(self.surface, config, source);
        }
        Err(failure)
    }
}

impl Gpu {
    pub(super) fn validate_config(
        &self,
        surface: &w::Surface<'_>,
        config: &w::SurfaceConfiguration,
    ) -> Result<()> {
        let caps = surface.get_capabilities(&self.adapter);
        if !caps.formats.contains(&config.format)
            || !caps.alpha_modes.contains(&config.alpha_mode)
            || !caps.present_modes.contains(&config.present_mode)
            || !caps.usages.contains(config.usage)
        {
            return Err(Error::Surface);
        }
        Ok(())
    }

    // Only the ignored synthetic readback tests may bypass surface matching.
    #[cfg(test)]
    pub(super) async fn offscreen() -> Result<Arc<Self>> {
        let instance = instance()?;
        for adapter in instance.enumerate_adapters(BACKEND.into()) {
            let format = w::TextureFormat::Rgba8Unorm;
            if candidate(&adapter).is_ok()
                && renderable(&adapter, format)
                && adapter
                    .get_texture_format_features(format)
                    .allowed_usages
                    .contains(w::TextureUsages::COPY_SRC)
            {
                if let Ok(gpu) = Self::connect(adapter).await {
                    return Ok(gpu);
                }
            }
        }
        Err(Error::Adapter)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_owns_the_binding_and_completion_without_raw_handle_wrappers() {
        fn send<T: Send + 'static>() {}
        send::<SurfaceFactory>();
        send::<BoundSurface>();
        send::<Screen>();
        send::<super::super::Completion>();
        fn require_send<T: Send>(_: T) {}
        let _check_open = |bound: BoundSurface| require_send(bound.open((1, 1), (1, 1)));
    }

    #[test]
    fn required_dimensions_respect_the_device_and_existing_texture_budget() {
        let mut limits = w::Limits::default();
        limits.max_texture_dimension_2d = 4096;
        let requested = required_limits(limits.clone());
        assert_eq!(requested.max_texture_dimension_2d, 4096);
        assert!(requested.check_limits(&limits));
        limits.max_texture_dimension_2d = 16384;
        assert_eq!(required_limits(limits).max_texture_dimension_2d, 8192);
    }

    #[test]
    fn surface_selection_skips_incompatible_formats_and_adapters() {
        use w::TextureFormat::{Bgra8Unorm, Bgra8UnormSrgb, Rgba8Unorm};
        let mut caps = w::SurfaceCapabilities::default();
        let target = (1920, 1080);
        let usable = |caps: &w::SurfaceCapabilities| configuration(caps, target, |_| true);
        assert!(matches!(usable(&caps), Err(Error::Surface)));
        caps.formats = vec![Bgra8UnormSrgb];
        caps.present_modes = vec![w::PresentMode::Fifo];
        assert!(matches!(usable(&caps), Err(Error::Surface)));
        let unsupported = caps;
        let mut caps = w::SurfaceCapabilities {
            formats: vec![Bgra8UnormSrgb, Bgra8Unorm, Rgba8Unorm],
            present_modes: vec![w::PresentMode::Fifo],
            ..Default::default()
        };
        let config = [&unsupported, &caps]
            .into_iter()
            .find_map(|c| configuration(c, target, |f| f == Rgba8Unorm).ok())
            .unwrap();
        assert_eq!(config.format, Rgba8Unorm);
        assert_eq!((config.width, config.height), target);
        assert_eq!(config.desired_maximum_frame_latency, 2);
        assert_eq!(usable(&caps).unwrap().format, Bgra8Unorm);
        assert!(configuration(&caps, target, |_| false).is_err());
        caps.present_modes = vec![w::PresentMode::Immediate];
        assert!(usable(&caps).is_err());
        caps.present_modes.push(w::PresentMode::Fifo);
        caps.alpha_modes.clear();
        assert!(usable(&caps).is_err());
        caps.alpha_modes.push(w::CompositeAlphaMode::Inherit);
        assert_eq!(
            usable(&caps).unwrap().alpha_mode,
            w::CompositeAlphaMode::Inherit
        );
        caps.usages = w::TextureUsages::COPY_SRC;
        assert!(usable(&caps).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn typed_pairs_reject_missing_display_or_child_before_wsi() {
        use std::ptr::NonNull;
        use w::rwh::{RawDisplayHandle as Display, RawWindowHandle as Window};
        // Type construction only. Never pass synthetic handles to a driver.
        let mut tokens = [0u8, 1];
        let d = NonNull::from(&mut tokens[0]).cast();
        let c = NonNull::from(&mut tokens[1]).cast();
        let child = XlibWindowHandle::new(42);
        let display = XlibDisplayHandle::new(Some(d), 0);
        assert!(xlib_target(XlibDisplayHandle::new(None, 0), child).is_err());
        assert!(xlib_target(XlibDisplayHandle::new(Some(d), -1), child).is_err());
        assert!(xlib_target(display, XlibWindowHandle::new(0)).is_err());
        assert!(matches!(
            xlib_target(display, child),
            Ok(w::SurfaceTargetUnsafe::RawHandle {
                raw_display_handle: Display::Xlib(_),
                raw_window_handle: Window::Xlib(_),
                ..
            })
        ));
        let display = WaylandDisplayHandle::new(d);
        assert!(wayland_target(display, WaylandWindowHandle::new(d)).is_err());
        assert!(matches!(
            wayland_target(display, WaylandWindowHandle::new(c)),
            Ok(w::SurfaceTargetUnsafe::RawHandle {
                raw_display_handle: Display::Wayland(_),
                raw_window_handle: Window::Wayland(_),
                ..
            })
        ));
    }
}
