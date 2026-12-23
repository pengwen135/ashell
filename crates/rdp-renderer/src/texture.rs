//! Single-producer D3D11 to DX12 handoff. COM stays inside wgpu's windows ABI.
use super::{dimensions, extent, w, Completion, Error, Gpu, Result, Screen};
use std::{
    os::windows::io::{FromRawHandle, OwnedHandle},
    sync::Arc,
    time::{Duration, Instant},
};
use windows::{
    core::PCWSTR,
    Win32::Graphics::{Direct3D12::*, Dxgi::Common::*},
};

pub struct SharedTexture {
    gpu: Arc<Gpu>,
    resource: ID3D12Resource,
    fence: ID3D12Fence,
    handles: [OwnedHandle; 2],
    size: (u32, u32),
    luid: u64,
}

impl Gpu {
    pub fn shared_texture(self: &Arc<Self>, size: (u32, u32)) -> Result<Arc<SharedTexture>> {
        dimensions(size, self.device.limits().max_texture_dimension_2d)?;
        // SAFETY: clone a COM reference while HAL holds its device lock. No
        // re-entry into wgpu until that lock has been released.
        self.checked(|| unsafe {
            let dev = self
                .device
                .as_hal::<w::hal::api::Dx12, _, _>(|d| d.map(|d| d.raw_device().clone()))
                .ok_or(Error::Adapter)?;
            let id = dev.GetAdapterLuid();
            let luid = ((id.HighPart as u32 as u64) << 32) | id.LowPart as u64;
            if luid == 0 {
                return Err(Error::Adapter);
            }
            let mut resource: Option<ID3D12Resource> = None;
            dev.CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES {
                    Type: D3D12_HEAP_TYPE_DEFAULT,
                    CreationNodeMask: 1,
                    VisibleNodeMask: 1,
                    ..Default::default()
                },
                D3D12_HEAP_FLAG_SHARED,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: size.0.into(),
                    Height: size.1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                    // Expose a render-target-capable RGBA8 surface for D3D11 interop.
                    Flags: D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS
                        | D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                    ..Default::default()
                },
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut resource,
            )
            .map_err(|_| Error::Device)?;
            let resource = resource.ok_or(Error::Device)?;
            let fence: ID3D12Fence = dev
                .CreateFence(0, D3D12_FENCE_FLAG_SHARED)
                .map_err(|_| Error::Device)?;
            // CreateSharedHandle requires GENERIC_ALL. Unnamed, non-inheritable.
            let share = |obj: &ID3D12DeviceChild| {
                dev.CreateSharedHandle(obj, None, 0x10000000, PCWSTR::null())
                    .map(|h| OwnedHandle::from_raw_handle(h.0))
                    .map_err(|_| Error::Device)
            };
            let handles = [share(&resource)?, share(&fence)?];
            Ok(Arc::new(SharedTexture {
                gpu: self.clone(),
                resource,
                fence,
                handles,
                size,
                luid,
            }))
        })
    }
}

fn ready(seq: u32) -> Result<u64> {
    (u64::from(seq) * 2)
        .checked_sub(1)
        .ok_or(Error::MissingBase)
}

impl SharedTexture {
    pub fn handles(&self) -> &[OwnedHandle; 2] {
        &self.handles
    }
    pub fn luid(&self) -> u64 {
        self.luid
    }

    pub fn wait_ready(&self, seq: u32) -> Result<()> {
        let target = ready(seq)?;
        let start = Instant::now();
        loop {
            self.gpu.check()?;
            let value = unsafe { self.fence.GetCompletedValue() };
            if value == target {
                return Ok(());
            }
            if value > target || start.elapsed() >= Duration::from_millis(200) {
                return Err(Error::Device);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Only after Completion::wait has observed the copy and draw.
    pub fn release(&self, seq: u32) -> Result<()> {
        let target = ready(seq)?;
        unsafe {
            if self.fence.GetCompletedValue() != target {
                return Err(Error::Device);
            }
            self.fence.Signal(target + 1).map_err(|_| Error::Device)
        }
    }
}

impl Screen {
    pub fn present_shared(
        &mut self,
        slot: &SharedTexture,
        epoch: u32,
        seq: u32,
        base: u32,
        full: bool,
        rects: &[[u32; 4]],
    ) -> Result<Completion> {
        let (width, height) = slot.size;
        let dst = &self.desktop.texture;
        if !Arc::ptr_eq(&self.gpu, &slot.gpu)
            || (dst.width(), dst.height()) != slot.size
            || epoch == 0
            || self.last.is_some_and(|(e, s)| epoch < e || seq <= s)
            || (full && (base != 0 || rects != [[0, 0, width, height]]))
            || (!full && (self.last != Some((epoch, base)) || base.checked_add(1) != Some(seq)))
            || unsafe { slot.fence.GetCompletedValue() } != ready(seq)?
        {
            return Err(Error::MissingBase);
        }
        if !(1..=4096).contains(&rects.len())
            || rects.iter().any(|&[x, y, w, h]| {
                w == 0 || h == 0 || x.saturating_add(w) > width || y.saturating_add(h) > height
            })
        {
            return Err(Error::Tile);
        }
        self.gpu.checked(|| {
            let desc = w::TextureDescriptor {
                label: Some("RDP shared input"),
                size: extent(width, height),
                mip_level_count: 1,
                sample_count: 1,
                dimension: w::TextureDimension::D2,
                format: w::TextureFormat::Rgba8Unorm,
                usage: w::TextureUsages::COPY_SRC,
                view_formats: &[],
            };
            // SAFETY: same device, exact descriptor, producer fence reached.
            // SIMULTANEOUS_ACCESS decays to COMMON after ExecuteCommandLists.
            // Import anew each lease so the tracker also starts in COMMON.
            let src = unsafe {
                let raw = w::hal::dx12::Device::texture_from_raw(
                    slot.resource.clone(),
                    desc.format,
                    desc.dimension,
                    desc.size,
                    1,
                    1,
                );
                self.gpu
                    .device
                    .create_texture_from_hal::<w::hal::api::Dx12>(raw, &desc)
            };
            let mut encoder = self.gpu.device.create_command_encoder(&Default::default());
            for &[x, y, w, h] in rects {
                let origin = w::Origin3d { x, y, z: 0 };
                encoder.copy_texture_to_texture(
                    w::TexelCopyTextureInfo {
                        origin,
                        ..src.as_image_copy()
                    },
                    w::TexelCopyTextureInfo {
                        origin,
                        ..dst.as_image_copy()
                    },
                    extent(w, h),
                );
            }
            self.gpu.queue.submit([encoder.finish()]);
            Ok(())
        })?;
        if full {
            self.desktop.hide();
        }
        let completion = self.draw(&[])?;
        self.last = Some((epoch, seq));
        Ok(completion)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn leases_do_not_wrap_or_reuse_release_values() {
        assert!(ready(0).is_err());
        assert_eq!(ready(1), Ok(1));
        assert_eq!(ready(12).unwrap() + 1, 24);
        assert_eq!(ready(u32::MAX).unwrap() + 1, 8589934590);
    }
}
