//! Native RDP tile uploads. No protocol parsing or window ownership in this crate.
use bytes::Bytes;
use std::io::Cursor;

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod cursor;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub use cursor::Sprite;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod gpu;
#[cfg(windows)]
pub use gpu::texture::SharedTexture;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use gpu::unix::{BoundSurface, SurfaceFactory};
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub use gpu::{Completion, Gpu, Screen};
#[cfg(target_os = "linux")]
pub use wgpu::rwh::{
    WaylandDisplayHandle, WaylandWindowHandle, XlibDisplayHandle, XlibWindowHandle,
};

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Tile,
    Adapter,
    Device,
    Surface,
    MissingBase,
}

pub type Result<T> = std::result::Result<T, Error>;

/// Source bytes belong to a private, validated snapshot or decoded pipe tile.
/// No copy is needed between an RGBA source and Queue::write_texture.
pub struct Tile {
    pub x: u32,
    pub y: u32,
    width: u32,
    height: u32,
    pixels: Bytes,
}

impl Tile {
    pub fn decode(
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        codec: u32,
        data: Bytes,
    ) -> Result<Self> {
        if width == 0 || height == 0 || width > 8192 || height > 8192 || width * height > 16_777_216
        {
            return Err(Error::Tile);
        }
        let len = (width * height * 4) as usize;
        let pixels = match codec {
            0 if data.len() == len => data,
            1 => {
                let mut decoder = png::Decoder::new(Cursor::new(data));
                decoder.set_limits(png::Limits {
                    bytes: len + 1024 * 1024,
                });
                let mut reader = decoder.read_info().map_err(|_| Error::Tile)?;
                let info = reader.info();
                if (info.width, info.height) != (width, height)
                    || info.bit_depth != png::BitDepth::Eight
                    || !matches!(info.color_type, png::ColorType::Rgb | png::ColorType::Rgba)
                    || info.animation_control.is_some()
                    || info.interlaced
                {
                    return Err(Error::Tile);
                }
                let mut buf = vec![0; len];
                let out = reader.next_frame(&mut buf).map_err(|_| Error::Tile)?;
                reader.finish().map_err(|_| Error::Tile)?;
                if out.color_type == png::ColorType::Rgb {
                    // Go encodes opaque RGBA tiles as RGB. Expand in-place from the end.
                    for i in (0..len / 4).rev() {
                        buf.copy_within(3 * i..3 * i + 3, 4 * i);
                        buf[4 * i + 3] = 255;
                    }
                }
                Bytes::from(buf)
            }
            _ => return Err(Error::Tile),
        };
        Ok(Self {
            x,
            y,
            width,
            height,
            pixels,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_shader_validates() {
        for source in [include_str!("desktop.wgsl"), include_str!("cursor.wgsl")] {
            let shader = naga::front::wgsl::parse_str(source).unwrap();
            naga::valid::Validator::new(
                naga::valid::ValidationFlags::all(),
                naga::valid::Capabilities::empty(),
            )
            .validate(&shader)
            .unwrap();
            assert_eq!(shader.entry_points.len(), 2);
        }
    }

    #[test]
    fn rgba_is_borrowed_and_bad_lengths_are_rejected() {
        let data = Bytes::from_static(&[1, 2, 3, 255]);
        let tile = Tile::decode(1, 0, 1, 1, 0, data.clone()).unwrap();
        assert_eq!(tile.pixels.as_ptr(), data.as_ptr());
        assert!(Tile::decode(0, 0, 1, 2, 0, data.clone()).is_err());
        assert!(Tile::decode(0, 0, u32::MAX, 2, 0, data.clone()).is_err());
        assert!(Tile::decode(0, 0, 1, 1, 1, data.clone()).is_err());
        assert!(Tile::decode(0, 0, 1, 1, 2, data).is_err());
    }

    #[test]
    fn go_png_opaque_and_rgba() {
        for color in [png::ColorType::Rgb, png::ColorType::Rgba] {
            let mut buf = Vec::new();
            let mut encoder = png::Encoder::new(&mut buf, 2, 1);
            encoder.set_color(color);
            let mut writer = encoder.write_header().unwrap();
            let expected = [10, 20, 30, 255, 40, 50, 60, 255];
            let rgb = [10, 20, 30, 40, 50, 60];
            writer
                .write_image_data(if color == png::ColorType::Rgb {
                    &rgb[..]
                } else {
                    &expected[..]
                })
                .unwrap();
            writer.finish().unwrap();
            let data = Bytes::from(buf);
            assert!(Tile::decode(0, 0, 1, 2, 1, data.clone()).is_err());
            let tile = Tile::decode(0, 0, 2, 1, 1, data).unwrap();
            assert_eq!(tile.pixels.as_ref(), &expected);
        }
    }
}
