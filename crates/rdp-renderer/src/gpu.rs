use super::{cursor::Layer, Error, Result, Sprite, Tile};
#[cfg(windows)]
#[path = "texture.rs"]
pub(crate) mod texture;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use wgpu as w;

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "unix.rs"]
pub(crate) mod unix;

#[cfg(windows)]
const BACKEND: w::Backend = w::Backend::Dx12;
#[cfg(target_os = "linux")]
const BACKEND: w::Backend = w::Backend::Vulkan;
#[cfg(target_os = "macos")]
const BACKEND: w::Backend = w::Backend::Metal;

fn hardware(backend: w::Backend, kind: w::DeviceType) -> Result<&'static str> {
    if backend != BACKEND
        || !matches!(
            kind,
            w::DeviceType::IntegratedGpu | w::DeviceType::DiscreteGpu
        )
    {
        return Err(Error::Adapter);
    }
    match backend {
        w::Backend::Vulkan => Ok("Vulkan"),
        w::Backend::Metal => Ok("Metal"),
        w::Backend::Dx12 => Ok("DX12"),
        _ => Err(Error::Adapter),
    }
}

fn dimensions((width, height): (u32, u32), limit: u32) -> Result<()> {
    if width == 0
        || height == 0
        || width > limit
        || height > limit
        || u64::from(width) * u64::from(height) > 16_777_216
    {
        return Err(Error::Surface);
    }
    Ok(())
}

// wgpu 24 has infallible-looking entry points that can unwind on native
// backend errors. Don't propagate those through the host event loop.
fn guard<T>(error: Error, f: impl FnOnce() -> Result<T>) -> Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or(Err(error))
}

fn instance() -> Result<w::Instance> {
    let backends = w::Backends::from(BACKEND);
    if !w::Instance::enabled_backend_features().contains(backends) {
        return Err(Error::Adapter);
    }
    guard(Error::Adapter, || {
        Ok(w::Instance::new(&w::InstanceDescriptor {
            backends,
            ..Default::default()
        }))
    })
}

pub struct Gpu {
    #[cfg(windows)]
    instance: w::Instance,
    adapter: w::Adapter,
    backend: &'static str,
    device: w::Device,
    queue: w::Queue,
    failed: Arc<AtomicBool>,
}

#[cfg(windows)]
type Receipt = Arc<AtomicBool>;
#[cfg(not(windows))]
type Receipt = w::SubmissionIndex;

/// Wait on the decode worker, never on the window thread or under the session mutex.
pub struct Completion(Arc<Gpu>, Receipt, std::time::Duration);

impl Completion {
    /// CPU time spent enqueuing texture writes. GPU completion is a separate fence.
    pub fn upload_time(&self) -> std::time::Duration {
        self.2
    }

    /// Wait for this submission, not for compositor scanout. wgpu 24's
    /// SurfaceTexture::present does not return a presentation status.
    pub fn wait(self) -> Result<()> {
        let Self(gpu, index, _) = self;
        gpu.checked(|| {
            #[cfg(not(windows))]
            let _ = gpu.device.poll(w::Maintain::WaitForSubmissionIndex(index));
            #[cfg(windows)]
            {
                // Dropping a timed-out spawn_blocking future does not stop a
                // blocking poll. Drive callbacks without waiting on a lost GPU.
                let start = std::time::Instant::now();
                while !index.load(Ordering::Acquire) {
                    gpu.check()?;
                    let _ = gpu.device.poll(w::Maintain::Poll);
                    if index.load(Ordering::Acquire) {
                        break;
                    }
                    if start.elapsed() >= std::time::Duration::from_secs(4) {
                        gpu.failed.store(true, Ordering::Release);
                        return Err(Error::Device);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }
            Ok(())
        })
    }
}

impl Gpu {
    #[cfg(windows)]
    pub async fn open() -> Result<Arc<Self>> {
        let instance = instance()?;
        let options = w::RequestAdapterOptions::default();
        let adapter = guard(Error::Adapter, || Ok(instance.request_adapter(&options)))?
            .await
            .ok_or(Error::Adapter)?;
        Self::connect(adapter, instance).await
    }

    async fn connect(
        adapter: w::Adapter,
        #[cfg(windows)] instance: w::Instance,
    ) -> Result<Arc<Self>> {
        let backend = guard(Error::Adapter, || {
            let info = adapter.get_info();
            hardware(info.backend, info.device_type)
        })?;
        #[cfg(windows)]
        let descriptor = w::DeviceDescriptor::default();
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let descriptor = guard(Error::Device, || {
            Ok(w::DeviceDescriptor {
                required_limits: unix::required_limits(adapter.limits()),
                ..Default::default()
            })
        })?;
        let (device, queue) = guard(Error::Device, || {
            if !descriptor.required_limits.check_limits(&adapter.limits()) {
                return Err(Error::Device);
            }
            Ok(adapter.request_device(&descriptor, None))
        })?
        .await
        .map_err(|_| Error::Device)?;
        guard(Error::Device, || {
            let failed = Arc::new(AtomicBool::new(false));
            let lost = failed.clone();
            device.set_device_lost_callback(move |_, _| lost.store(true, Ordering::Release));
            let error = failed.clone();
            device.on_uncaptured_error(Box::new(move |_| error.store(true, Ordering::Release)));
            let gpu = Arc::new(Self {
                #[cfg(windows)]
                instance,
                adapter,
                backend,
                device,
                queue,
                failed,
            });
            gpu.check()?;
            Ok(gpu)
        })
    }

    /// Actual, verified adapter backend. Never inferred from the host OS.
    pub fn backend_name(&self) -> &'static str {
        self.backend
    }

    fn checked<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        self.check()?;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).map_err(|_| {
            self.failed.store(true, Ordering::Release);
            Error::Device
        })?;
        self.check()?;
        result
    }

    pub fn check(&self) -> Result<()> {
        if self.failed.load(Ordering::Acquire) {
            Err(Error::Device)
        } else {
            Ok(())
        }
    }

    /// # Safety
    /// visual must be a live IDCompositionVisual on the owning UI thread.
    /// DX12 takes its own COM reference during create_surface_unsafe.
    #[cfg(windows)]
    pub unsafe fn screen(
        self: &Arc<Self>,
        visual: *mut std::ffi::c_void,
        target: (u32, u32),
        source: (u32, u32),
    ) -> Result<Screen> {
        self.check()?;
        let limit = self.device.limits().max_texture_dimension_2d;
        dimensions(target, limit)?;
        dimensions(source, limit)?;
        if visual.is_null() {
            return Err(Error::Surface);
        }
        let surface = guard(Error::Surface, || unsafe {
            self.instance
                .create_surface_unsafe(w::SurfaceTargetUnsafe::CompositionVisual(visual))
                .map_err(|_| Error::Surface)
        })?;
        self.checked(|| {
            let mut config = surface
                .get_default_config(&self.adapter, target.0, target.1)
                .ok_or(Error::Surface)?;
            config.format = surface
                .get_capabilities(&self.adapter)
                .formats
                .into_iter()
                .find(|f| {
                    matches!(
                        f,
                        w::TextureFormat::Bgra8Unorm | w::TextureFormat::Rgba8Unorm
                    )
                })
                .ok_or(Error::Surface)?;
            config.present_mode = w::PresentMode::Fifo;
            config.desired_maximum_frame_latency = 2;
            self.attach(surface, config, source)
        })
    }

    fn attach(
        self: &Arc<Self>,
        surface: w::Surface<'static>,
        config: w::SurfaceConfiguration,
        source: (u32, u32),
    ) -> Result<Screen> {
        self.checked(|| {
            let limit = self.device.limits().max_texture_dimension_2d;
            dimensions((config.width, config.height), limit)?;
            dimensions(source, limit)?;
            surface.configure(&self.device, &config);
            self.check()?;
            let desktop = self.desktop(config.format, source)?;
            Ok(Screen {
                surface,
                config,
                desktop,
                gpu: self.clone(),
                last: None,
            })
        })
    }

    fn desktop(&self, format: w::TextureFormat, source: (u32, u32)) -> Result<Desktop> {
        dimensions(source, self.device.limits().max_texture_dimension_2d)?;
        let texture = self.device.create_texture(&w::TextureDescriptor {
            label: Some("RDP desktop"),
            size: extent(source.0, source.1),
            mip_level_count: 1,
            sample_count: 1,
            dimension: w::TextureDimension::D2,
            format: w::TextureFormat::Rgba8Unorm,
            usage: w::TextureUsages::TEXTURE_BINDING | w::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let shader = self.device.create_shader_module(w::ShaderModuleDescriptor {
            label: Some("RDP scale"),
            source: w::ShaderSource::Wgsl(include_str!("desktop.wgsl").into()),
        });
        let pipeline = self
            .device
            .create_render_pipeline(&w::RenderPipelineDescriptor {
                label: Some("RDP scale"),
                layout: None,
                vertex: w::VertexState {
                    module: &shader,
                    entry_point: Some("vertex"),
                    buffers: &[],
                    compilation_options: Default::default(),
                },
                fragment: Some(w::FragmentState {
                    module: &shader,
                    entry_point: Some("fragment"),
                    targets: &[Some(format.into())],
                    compilation_options: Default::default(),
                }),
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                multiview: None,
                cache: None,
            });
        let sampler = self.device.create_sampler(&w::SamplerDescriptor {
            mag_filter: w::FilterMode::Linear,
            min_filter: w::FilterMode::Linear,
            ..Default::default()
        });
        let view = texture.create_view(&Default::default());
        let bindings = self.device.create_bind_group(&w::BindGroupDescriptor {
            label: Some("RDP desktop"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                w::BindGroupEntry {
                    binding: 0,
                    resource: w::BindingResource::TextureView(&view),
                },
                w::BindGroupEntry {
                    binding: 1,
                    resource: w::BindingResource::Sampler(&sampler),
                },
            ],
        });
        self.check()?;
        Ok(Desktop {
            format,
            cursor: None,
            texture,
            pipeline,
            bindings,
        })
    }
}

fn extent(width: u32, height: u32) -> w::Extent3d {
    w::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    }
}

/// One exclusive presentation target. Serialize all calls and wait for each
/// returned Completion before acknowledging a batch or releasing the child.
/// Drop and rebind after a Surface or Device error. A replacement Screen has
/// no delta base. Unix hosts must pause acquisition while hidden or minimized.
pub struct Screen {
    surface: w::Surface<'static>,
    config: w::SurfaceConfiguration,
    desktop: Desktop,
    gpu: Arc<Gpu>,
    last: Option<(u32, u32)>,
}

struct Desktop {
    format: w::TextureFormat,
    cursor: Option<Layer>,
    texture: w::Texture,
    pipeline: w::RenderPipeline,
    bindings: w::BindGroup,
}

fn validate_batch(
    last: Option<(u32, u32)>,
    epoch: u32,
    seq: u32,
    base: u32,
    full: bool,
    size: (u32, u32),
    tiles: &[Tile],
) -> Result<()> {
    if epoch == 0
        || seq == 0
        || (full && base != 0)
        || last.is_some_and(|(e, s)| epoch < e || seq <= s)
        || (!full && (last != Some((epoch, base)) || base.checked_add(1) != Some(seq)))
    {
        return Err(Error::MissingBase);
    }
    if !(1..=4096).contains(&tiles.len()) {
        return Err(Error::Tile);
    }
    let mut remaining = u64::from(size.0) * u64::from(size.1);
    for tile in tiles {
        if tile.x.saturating_add(tile.width) > size.0 || tile.y.saturating_add(tile.height) > size.1
        {
            return Err(Error::Tile);
        }
        remaining = remaining
            .checked_sub(u64::from(tile.width) * u64::from(tile.height))
            .ok_or(Error::Tile)?;
    }
    if full && remaining != 0 {
        return Err(Error::Tile);
    }
    Ok(())
}

impl Screen {
    pub fn backend_name(&self) -> &'static str {
        self.gpu.backend_name()
    }

    pub fn check(&self) -> Result<()> {
        self.gpu.check()
    }

    /// The caller validates full-frame coverage before decoding. Submit every
    /// dirty tile together and present exactly once, including multi-tile PNGs.
    pub fn present(
        &mut self,
        epoch: u32,
        seq: u32,
        base: u32,
        full: bool,
        tiles: &[Tile],
    ) -> Result<Completion> {
        self.gpu.check()?;
        validate_batch(
            self.last,
            epoch,
            seq,
            base,
            full,
            (self.desktop.texture.width(), self.desktop.texture.height()),
            tiles,
        )?;
        if full {
            self.desktop.hide();
        }
        let completion = self.draw(tiles)?;
        self.last = Some((epoch, seq));
        Ok(completion)
    }

    /// Only present the overlay. Never advance the delta base or write desktop pixels.
    pub fn cursor(&mut self, epoch: u32, sprite: Option<Sprite>) -> Result<Completion> {
        self.gpu.check()?;
        if self.last.map(|(e, _)| e) != Some(epoch) {
            return Err(Error::MissingBase);
        }
        self.gpu
            .checked(|| self.desktop.set_cursor(&self.gpu, sprite))?;
        self.draw(&[])
    }

    /// Clear even while waiting for the first frame of a replacement epoch.
    pub fn clear_cursor(&mut self) -> Result<Option<Completion>> {
        self.gpu.check()?;
        if self.desktop.hide() {
            return self.draw(&[]).map(Some);
        }
        Ok(None)
    }

    /// Resize in physical pixels. Redraw the persistent texture without
    /// generating another ACK. On Unix the render worker waits for that draw.
    pub fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        self.gpu.check()?;
        if (width, height) == (self.config.width, self.config.height) {
            return Ok(());
        }
        dimensions(
            (width, height),
            self.gpu.device.limits().max_texture_dimension_2d,
        )?;
        let mut config = self.config.clone();
        config.width = width;
        config.height = height;
        self.configure(&config)?;
        self.config = config;
        if self.last.is_some() {
            let redraw = self.draw(&[])?;
            #[cfg(not(windows))]
            redraw.wait()?;
            #[cfg(windows)]
            drop(redraw); // existing nonblocking DirectComposition UI path
        }
        self.gpu.check()
    }

    fn configure(&self, config: &w::SurfaceConfiguration) -> Result<()> {
        self.gpu.checked(|| {
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            self.gpu.validate_config(&self.surface, config)?;
            self.surface.configure(&self.gpu.device, config);
            Ok(())
        })
    }

    fn draw(&mut self, tiles: &[Tile]) -> Result<Completion> {
        let result = self.gpu.checked(|| self.submit(tiles));
        if result.is_err() {
            // Submission/presentation may have touched the texture.
            self.last = None;
            self.desktop.hide();
        }
        result
    }

    fn submit(&self, tiles: &[Tile]) -> Result<Completion> {
        let output = match self.surface.get_current_texture() {
            Ok(output) => output,
            Err(error) if reconfigure(&error) => {
                self.configure(&self.config)?;
                self.surface
                    .get_current_texture()
                    .map_err(|_| Error::Surface)?
            }
            Err(_) => return Err(Error::Surface),
        };
        let view = output.texture.create_view(&Default::default());
        let completion = self.desktop.render(&self.gpu, &view, tiles)?;
        output.present();
        self.gpu.check()?;
        Ok(completion)
    }
}

fn reconfigure(error: &w::SurfaceError) -> bool {
    matches!(error, w::SurfaceError::Outdated)
        || (cfg!(windows) && matches!(error, w::SurfaceError::Lost))
}

impl Desktop {
    fn hide(&mut self) -> bool {
        self.cursor
            .as_mut()
            .is_some_and(|layer| std::mem::take(&mut layer.visible))
    }

    fn set_cursor(&mut self, gpu: &Gpu, sprite: Option<Sprite>) -> Result<()> {
        if let Some(sprite) = sprite {
            self.cursor
                .get_or_insert_with(|| Layer::new(&gpu.device, self.format))
                .set(
                    &gpu.queue,
                    (self.texture.width(), self.texture.height()),
                    sprite,
                )?;
        } else {
            self.hide();
        }
        Ok(())
    }

    fn render(&self, gpu: &Arc<Gpu>, view: &w::TextureView, tiles: &[Tile]) -> Result<Completion> {
        let started = std::time::Instant::now();
        for t in tiles {
            gpu.queue.write_texture(
                w::TexelCopyTextureInfo {
                    texture: &self.texture,
                    mip_level: 0,
                    origin: w::Origin3d {
                        x: t.x,
                        y: t.y,
                        z: 0,
                    },
                    aspect: w::TextureAspect::All,
                },
                &t.pixels,
                w::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(4 * t.width),
                    rows_per_image: Some(t.height),
                },
                extent(t.width, t.height),
            );
        }
        let upload = started.elapsed();
        log::trace!("RDP queue upload: {} tiles in {:?}", tiles.len(), upload);
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&w::RenderPassDescriptor {
                label: Some("RDP present"),
                color_attachments: &[Some(w::RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    ops: w::Operations {
                        load: w::LoadOp::Clear(w::Color::BLACK),
                        store: w::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.bindings, &[]);
            pass.draw(0..3, 0..1);
            if let Some(layer) = &self.cursor {
                layer.draw(&mut pass);
            }
        }
        let submission = gpu.queue.submit([encoder.finish()]);
        #[cfg(not(windows))]
        let index = submission;
        #[cfg(windows)]
        let index = {
            let _ = submission;
            let done = Arc::new(AtomicBool::new(false));
            let signal = done.clone();
            gpu.queue
                .on_submitted_work_done(move || signal.store(true, Ordering::Release));
            done
        };
        gpu.check()?;
        Ok(Completion(gpu.clone(), index, upload))
    }
}

#[cfg(test)]
#[path = "readback.rs"]
mod readback;

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;

    #[test]
    fn only_verified_hardware_on_the_requested_backend() {
        for (backend, name) in [
            (w::Backend::Dx12, "DX12"),
            (w::Backend::Vulkan, "Vulkan"),
            (w::Backend::Metal, "Metal"),
            (w::Backend::Gl, "GL"),
        ] {
            for kind in [w::DeviceType::IntegratedGpu, w::DeviceType::DiscreteGpu] {
                let expected = if backend == BACKEND && backend != w::Backend::Gl {
                    Ok(name)
                } else {
                    Err(Error::Adapter)
                };
                assert_eq!(hardware(backend, kind), expected);
            }
            for kind in [
                w::DeviceType::Cpu,
                w::DeviceType::Other,
                w::DeviceType::VirtualGpu,
            ] {
                assert_eq!(hardware(backend, kind), Err(Error::Adapter));
            }
        }
    }

    #[test]
    fn physical_extent_and_reconfiguration_limits() {
        for size in [
            (0, 1),
            (1, 0),
            (8193, 1),
            (4096, 4097),
            (u32::MAX, u32::MAX),
        ] {
            assert_eq!(dimensions(size, 8192), Err(Error::Surface));
        }
        assert_eq!(dimensions((8192, 2048), 8192), Ok(()));
        assert_eq!(dimensions((1025, 1), 1024), Err(Error::Surface));
        assert!(reconfigure(&w::SurfaceError::Outdated));
        assert_eq!(reconfigure(&w::SurfaceError::Lost), cfg!(windows));
        for error in [
            w::SurfaceError::Timeout,
            w::SurfaceError::Other,
            w::SurfaceError::OutOfMemory,
        ] {
            assert!(!reconfigure(&error));
        }
    }

    #[test]
    fn batch_requires_a_current_base_and_bounded_tiles() {
        let part = |x| Tile::decode(x, 0, 1, 1, 0, Bytes::from_static(&[0; 4])).unwrap();
        let full = [part(0), part(1)];
        let patch = &full[1..];
        let size = (2, 1);
        let last = Some((3, 5));
        assert_eq!(validate_batch(None, 3, 5, 0, true, size, &full), Ok(()));
        assert_eq!(
            validate_batch(None, 3, 5, 0, true, size, patch),
            Err(Error::Tile)
        );
        assert_eq!(
            validate_batch(None, 3, 6, 5, false, size, patch),
            Err(Error::MissingBase)
        );
        assert_eq!(validate_batch(last, 3, 6, 5, false, size, patch), Ok(()));
        for (epoch, seq, base, complete) in [
            (4, 6, 5, false),
            (3, 6, 4, false),
            (3, 7, 5, false),
            (3, 6, 5, true),
            (2, 6, 0, true),
            (3, 5, 0, true),
            (0, 6, 0, true),
            (4, 0, 0, true),
        ] {
            assert_eq!(
                validate_batch(last, epoch, seq, base, complete, size, &full),
                Err(Error::MissingBase)
            );
        }
        for tiles in [
            vec![],
            vec![part(u32::MAX)],
            vec![part(1), part(1), part(1)],
            (0..4097).map(|_| part(0)).collect(),
        ] {
            assert_eq!(
                validate_batch(last, 3, 6, 5, false, size, &tiles),
                Err(Error::Tile)
            );
        }
    }
}
