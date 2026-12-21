use super::{Error, Result};
use bytes::Bytes;
use wgpu as w;

/// Straight RGBA8, top-down and tightly packed. Coordinates are desktop pixels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sprite {
    pub position: (u32, u32),
    pub hotspot: (u32, u32),
    pub size: (u32, u32),
    pub pixels: Bytes,
}

const LIMIT: u32 = 96;

impl Sprite {
    fn uniform(&self, source: (u32, u32)) -> Result<[u8; 24]> {
        let (w, h) = self.size;
        let (x, y) = self.position;
        let (hx, hy) = self.hotspot;
        if w > LIMIT
            || h > LIMIT
            || hx >= w
            || hy >= h
            || x >= source.0
            || y >= source.1
            || self.pixels.len() != (w * h * 4) as usize
        {
            return Err(Error::Tile);
        }
        let mut data = [0; 24];
        for (dst, f) in data.chunks_exact_mut(4).zip([
            x as f32 - hx as f32,
            y as f32 - hy as f32,
            w as f32,
            h as f32,
            source.0 as f32,
            source.1 as f32,
        ]) {
            dst.copy_from_slice(&f.to_le_bytes());
        }
        Ok(data)
    }
}

/// One cached shape per screen. Moves update just six floats.
pub(super) struct Layer {
    texture: w::Texture,
    uniform: w::Buffer,
    pipeline: w::RenderPipeline,
    bindings: w::BindGroup,
    cached: Option<Sprite>,
    pub visible: bool,
}

impl Layer {
    pub fn new(device: &w::Device, format: w::TextureFormat) -> Self {
        let texture = device.create_texture(&w::TextureDescriptor {
            label: Some("RDP cursor"),
            size: w::Extent3d {
                width: LIMIT,
                height: LIMIT,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: w::TextureDimension::D2,
            format: w::TextureFormat::Rgba8Unorm,
            usage: w::TextureUsages::TEXTURE_BINDING | w::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let uniform = device.create_buffer(&w::BufferDescriptor {
            label: Some("RDP cursor coordinates"),
            size: 24,
            usage: w::BufferUsages::UNIFORM | w::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let module = device.create_shader_module(w::ShaderModuleDescriptor {
            label: Some("RDP cursor"),
            source: w::ShaderSource::Wgsl(include_str!("cursor.wgsl").into()),
        });
        let pipeline = device.create_render_pipeline(&w::RenderPipelineDescriptor {
            label: Some("RDP cursor"),
            layout: None,
            vertex: w::VertexState {
                module: &module,
                entry_point: Some("vertex"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(w::FragmentState {
                module: &module,
                entry_point: Some("fragment"),
                targets: &[Some(w::ColorTargetState {
                    format,
                    blend: Some(w::BlendState::ALPHA_BLENDING),
                    write_mask: w::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: w::PrimitiveState {
                topology: w::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        let bindings = device.create_bind_group(&w::BindGroupDescriptor {
            label: Some("RDP cursor"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                w::BindGroupEntry {
                    binding: 0,
                    resource: w::BindingResource::TextureView(
                        &texture.create_view(&Default::default()),
                    ),
                },
                w::BindGroupEntry {
                    binding: 1,
                    resource: uniform.as_entire_binding(),
                },
            ],
        });
        Self {
            texture,
            uniform,
            pipeline,
            bindings,
            cached: None,
            visible: false,
        }
    }

    pub fn set(&mut self, queue: &w::Queue, source: (u32, u32), sprite: Sprite) -> Result<()> {
        let data = sprite.uniform(source)?;
        let (width, height) = sprite.size;
        if self
            .cached
            .as_ref()
            .is_none_or(|old| old.size != sprite.size || old.pixels != sprite.pixels)
        {
            queue.write_texture(
                self.texture.as_image_copy(),
                &sprite.pixels,
                w::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(4 * width),
                    rows_per_image: Some(height),
                },
                w::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
            );
        }
        queue.write_buffer(&self.uniform, 0, &data);
        self.cached = Some(sprite);
        self.visible = true;
        Ok(())
    }

    pub fn draw(&self, pass: &mut w::RenderPass<'_>) {
        if self.visible {
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.bindings, &[]);
            pass.draw(0..4, 0..1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uniform_keeps_negative_origin_and_rejects_invalid_shapes() {
        let valid = Sprite {
            position: (0, 0),
            hotspot: (95, 1),
            size: (96, 2),
            pixels: Bytes::from(vec![0; 96 * 2 * 4]),
        };
        let bytes = valid.uniform((128, 64)).unwrap();
        for (chunk, value) in bytes.chunks_exact(4).zip([-95f32, -1., 96., 2., 128., 64.]) {
            assert_eq!(chunk, value.to_le_bytes());
        }
        for bad in [
            Sprite {
                size: (0, 1),
                ..valid.clone()
            },
            Sprite {
                size: (97, 2),
                ..valid.clone()
            },
            Sprite {
                hotspot: (96, 0),
                ..valid.clone()
            },
            Sprite {
                position: (0, 64),
                ..valid.clone()
            },
            Sprite {
                pixels: Bytes::new(),
                ..valid
            },
        ] {
            assert_eq!(bad.uniform((128, 64)), Err(Error::Tile));
        }
    }
}
