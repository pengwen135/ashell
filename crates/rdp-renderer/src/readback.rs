use super::*;
use bytes::Bytes;
use std::task::{Context, Poll, Wake, Waker};
use std::thread;

fn open() -> Arc<Gpu> {
    struct Waiting(thread::Thread);
    impl Wake for Waiting {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(Waiting(thread::current())));
    #[cfg(windows)]
    let mut future = Box::pin(Gpu::open());
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let mut future = Box::pin(Gpu::offscreen());
    loop {
        match std::future::Future::poll(future.as_mut(), &mut Context::from_waker(&waker)) {
            Poll::Ready(gpu) => return gpu.unwrap(),
            Poll::Pending => thread::park(),
        }
    }
}

// Read only this synthetic 8x8 attachment. No window or desktop capture.
fn read(gpu: &Arc<Gpu>, desktop: &Desktop, tiles: &[Tile]) -> Vec<u8> {
    let output = gpu.device.create_texture(&w::TextureDescriptor {
        label: Some("cursor test output"),
        size: extent(8, 8),
        mip_level_count: 1,
        sample_count: 1,
        dimension: w::TextureDimension::D2,
        format: desktop.format,
        usage: w::TextureUsages::RENDER_ATTACHMENT | w::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = output.create_view(&Default::default());
    desktop.render(gpu, &view, tiles).unwrap().wait().unwrap();
    let buffer = gpu.device.create_buffer(&w::BufferDescriptor {
        label: None,
        size: 8 * 256,
        usage: w::BufferUsages::COPY_DST | w::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        output.as_image_copy(),
        w::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: w::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(256),
                rows_per_image: Some(8),
            },
        },
        extent(8, 8),
    );
    gpu.queue.submit([encoder.finish()]);
    let slice = buffer.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(w::MapMode::Read, move |result| tx.send(result).unwrap());
    let _ = gpu.device.poll(w::Maintain::Wait);
    rx.recv().unwrap().unwrap();
    let data = slice.get_mapped_range().to_vec();
    buffer.unmap();
    data
}

#[cfg(windows)]
#[test]
#[ignore = "requires hardware DX12"]
fn dx12_offscreen_cursor_pixels() {
    let gpu = open();
    assert_eq!(gpu.adapter.get_info().backend, w::Backend::Dx12);
    assert_eq!(gpu.backend_name(), "DX12");
    check_pixels(gpu);
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires hardware Vulkan"]
fn vulkan_offscreen_cursor_pixels() {
    let gpu = open();
    assert_eq!(gpu.adapter.get_info().backend, w::Backend::Vulkan);
    assert_eq!(gpu.backend_name(), "Vulkan");
    check_pixels(gpu);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires hardware Metal"]
fn metal_offscreen_cursor_pixels() {
    let gpu = open();
    assert_eq!(gpu.adapter.get_info().backend, w::Backend::Metal);
    assert_eq!(gpu.backend_name(), "Metal");
    check_pixels(gpu);
}

fn check_pixels(gpu: Arc<Gpu>) {
    let info = gpu.adapter.get_info();
    eprintln!(
        "GPU {} {:?} {:?} driver {} {}",
        info.name, info.device_type, info.backend, info.driver, info.driver_info
    );
    assert_eq!(info.backend, BACKEND);
    assert_ne!(info.device_type, w::DeviceType::Cpu);
    let mut desktop = gpu.desktop(w::TextureFormat::Rgba8Unorm, (4, 4)).unwrap();
    let background = [20, 40, 60, 255];
    let full = Tile::decode(0, 0, 4, 4, 0, Bytes::from(background.repeat(16))).unwrap();
    let base = read(&gpu, &desktop, &[full]);
    let mut sprite = Sprite {
        position: (2, 2),
        hotspot: (1, 1),
        size: (2, 2),
        pixels: Bytes::from_static(&[255, 0, 0, 255, 0, 255, 0, 0, 0, 0, 255, 128, 7, 8, 9, 255]),
    };
    let pixel = |data: &[u8], x: usize, y: usize| -> [u8; 4] {
        let start = y * 256 + x * 4;
        data[start..start + 4].try_into().unwrap()
    };
    for pos in [(2, 2), (0, 0), (3, 3), (0, 3), (3, 0)] {
        sprite.position = pos;
        desktop.set_cursor(&gpu, Some(sprite.clone())).unwrap();
        let data = read(&gpu, &desktop, &[]);
        for y in 0..8 {
            for x in 0..8 {
                let dx = (x / 2) as i32 - pos.0 as i32;
                let dy = (y / 2) as i32 - pos.1 as i32;
                let expected = match (dx, dy) {
                    (-1, -1) => [255, 0, 0, 255],
                    (-1, 0) => [10, 20, 158, 255],
                    (0, 0) => [7, 8, 9, 255],
                    _ => background,
                };
                let actual = pixel(&data, x, y);
                assert!(
                    actual
                        .into_iter()
                        .zip(expected)
                        .all(|(a, b)| a.abs_diff(b) <= 1),
                    "{pos:?} ({x},{y}) {actual:?} expected {expected:?}"
                );
            }
        }
        eprintln!("2x hotspot={pos:?} pixels=64 OK");
    }
    desktop.set_cursor(&gpu, None).unwrap();
    let cleared = read(&gpu, &desktop, &[]);
    for y in 0..8 {
        for x in 0..8 {
            assert_eq!(pixel(&base, x, y), pixel(&cleared, x, y));
        }
    }
    sprite.position = (4, 0);
    assert!(desktop.set_cursor(&gpu, Some(sprite)).is_err());
    // Update only one corner. The opposite corner must still contain the
    // original pixels after all cursor draws and the scaled redraw.
    let patch = Tile::decode(0, 0, 1, 1, 0, Bytes::from_static(&[80, 90, 100, 255])).unwrap();
    let updated = read(&gpu, &desktop, &[patch]);
    assert_eq!(pixel(&updated, 0, 0), [80, 90, 100, 255]);
    assert_eq!(pixel(&updated, 7, 7), background);
    let redraw = read(&gpu, &desktop, &[]);
    for y in 0..8 {
        for x in 0..8 {
            assert_eq!(pixel(&updated, x, y), pixel(&redraw, x, y));
        }
    }
    gpu.check().unwrap();
}
