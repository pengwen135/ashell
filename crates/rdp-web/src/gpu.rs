use super::Size;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use wasm_bindgen::prelude::*;
use web_sys::HtmlCanvasElement;
use wgpu::{util::TextureBlitter, *};

#[wasm_bindgen]
pub struct Desktop {
    surface: Surface<'static>,
    device: Device,
    queue: Queue,
    texture: Texture,
    view: TextureView,
    blitter: TextureBlitter,
    size: Size,
    failed: Arc<AtomicBool>,
}

fn error(message: &str) -> JsValue {
    JsValue::from_str(message)
}

#[wasm_bindgen(js_name = createDesktop)]
pub async fn create_desktop(canvas: HtmlCanvasElement, gl: bool) -> Result<Desktop, JsValue> {
    let size = Size { width: canvas.width(), height: canvas.height() };
    if !size.valid() {
        return Err(error("size"));
    }
    let instance = Instance::new(&InstanceDescriptor {
        backends: if gl { Backends::GL } else { Backends::BROWSER_WEBGPU },
        ..Default::default()
    });
    let surface = instance.create_surface(SurfaceTarget::Canvas(canvas))
        .map_err(|_| error("surface"))?;
    let adapter = instance.request_adapter(&RequestAdapterOptions {
        compatible_surface: Some(&surface),
        power_preference: PowerPreference::LowPower,
        force_fallback_adapter: false,
    }).await.ok_or_else(|| error("adapter"))?;
    let expected = if gl { Backend::Gl } else { Backend::BrowserWebGpu };
    if adapter.get_info().backend != expected {
        return Err(error("backend"));
    }
    let limits = adapter.limits();
    if size.width.max(size.height) > limits.max_texture_dimension_2d {
        return Err(error("limits"));
    }
    let (device, queue) = adapter.request_device(&DeviceDescriptor {
        label: Some("RDP Web"),
        required_features: Features::empty(),
        // ANGLE software adapters can expose lower limits than the generic
        // downlevel defaults. WebGL uses the existing context's own limits.
        required_limits: if gl { limits } else {
            Limits::downlevel_webgl2_defaults().using_resolution(limits)
        },
        memory_hints: MemoryHints::MemoryUsage,
    }, None).await.map_err(|_| error("device"))?;

    let failed = Arc::new(AtomicBool::new(false));
    // wgpu 24's browser backend drops its wasm-bindgen closure immediately
    // after registering it. The host observes GPUDevice.lost on the canvas
    // instead. The GLES backend uses wgpu-core and owns its callback.
    if gl {
        let lost = failed.clone();
        device.set_device_lost_callback(move |_, _| lost.store(true, Ordering::Release));
    }
    let uncaptured = failed.clone();
    device.on_uncaptured_error(Box::new(move |_| uncaptured.store(true, Ordering::Release)));

    let config = surface.get_default_config(&adapter, size.width, size.height)
        .ok_or_else(|| error("config"))?;
    device.push_error_scope(ErrorFilter::Validation);
    surface.configure(&device, &config);
    // Preserve the wire RGB bytes across the final sRGB conversion.
    let format = if config.format.is_srgb() {
        TextureFormat::Rgba8UnormSrgb
    } else {
        TextureFormat::Rgba8Unorm
    };
    let texture = device.create_texture(&TextureDescriptor {
        label: Some("RDP retained desktop"),
        size: Extent3d { width: size.width, height: size.height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format,
        usage: TextureUsages::COPY_DST | TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let view = texture.create_view(&TextureViewDescriptor::default());
    let blitter = TextureBlitter::new(&device, config.format);
    if device.pop_error_scope().await.is_some() || failed.load(Ordering::Acquire) {
        return Err(error("pipeline"));
    }
    Ok(Desktop { surface, device, queue, texture, view, blitter, size, failed })
}

#[wasm_bindgen]
impl Desktop {
    pub fn lost(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }

    // write_texture accepts tightly packed rows, including partial edge tiles.
    pub fn upload(&self, x: u32, y: u32, width: u32, height: u32, rgba: &[u8]) -> Result<(), JsValue> {
        if self.lost() || !self.size.accepts(x, y, width, height, rgba.len()) {
            return Err(error("upload"));
        }
        self.queue.write_texture(
            TexelCopyTextureInfo {
                texture: &self.texture,
                mip_level: 0,
                origin: Origin3d { x, y, z: 0 },
                aspect: TextureAspect::All,
            },
            rgba,
            TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
            },
            Extent3d { width, height, depth_or_array_layers: 1 },
        );
        Ok(())
    }

    pub async fn present(&self) -> Result<(), JsValue> {
        if self.lost() {
            return Err(error("lost"));
        }
        let output = self.surface.get_current_texture().map_err(|_| error("acquire"))?;
        self.device.push_error_scope(ErrorFilter::Validation);
        let target = output.texture.create_view(&TextureViewDescriptor::default());
        let mut encoder = self.device.create_command_encoder(&CommandEncoderDescriptor::default());
        self.blitter.copy(&self.device, &mut encoder, &self.view, &target);
        self.queue.submit(Some(encoder.finish()));
        output.present();
        if self.device.pop_error_scope().await.is_some() || self.lost() {
            return Err(error("present"));
        }
        Ok(())
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        self.texture.destroy();
        self.device.destroy();
    }
}
