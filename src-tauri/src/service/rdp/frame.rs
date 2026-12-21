//! Validate each helper batch before it can reach any renderer.
use bytes::Bytes;
use std::io::{Error, ErrorKind, Result};

fn invalid() -> Error {
    Error::new(ErrorKind::InvalidData, "invalid RDP batch")
}

fn take<'a>(input: &mut &'a [u8], len: usize) -> Result<&'a [u8]> {
    if len > input.len() {
        return Err(invalid());
    }
    let (head, rest) = input.split_at(len);
    *input = rest;
    Ok(head)
}

fn word(input: &mut &[u8]) -> Result<u32> {
    Ok(u32::from_le_bytes(take(input, 4)?.try_into().unwrap()))
}

#[derive(Clone)]
pub struct Frame {
    pub epoch: u32,
    pub seq: u32,
    pub base: u32,
    pub full: bool,
    pub bytes: Bytes,
    // Canvas clients receive the original validated bytes. Only the native
    // renderer needs to retain individual slices after parsing.
    #[cfg(any(
        test,
        all(windows, feature = "desktop"),
        all(
            feature = "desktop",
            any(target_os = "linux", target_os = "macos"),
            any(target_arch = "x86_64", target_arch = "aarch64")
        )
    ))]
    pub parts: Vec<Part>,
}

#[cfg(any(
    test,
    all(windows, feature = "desktop"),
    all(
        feature = "desktop",
        any(target_os = "linux", target_os = "macos"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    )
))]
/// Validated slices share the input allocation. The consumer does not need
/// to walk the wire format or retain a pointer into the helper process.
#[derive(Clone)]
pub struct Part {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub codec: u32,
    pub data: Bytes,
}

/// Callbacks must enqueue without blocking. A dropped batch requires a full refresh.
pub trait FrameConsumer: Send + Sync {
    fn submit(&self, frame: Frame) -> Result<()>;
}

impl Frame {
    pub fn parse(bytes: Bytes, width: u32, height: u32) -> Result<Self> {
        super::super::host::validate_size(width.into(), height.into()).map_err(|_| invalid())?;
        let mut input = bytes.as_ref();
        if word(&mut input)? != 1 {
            return Err(invalid());
        }
        let epoch = word(&mut input)?;
        let seq = word(&mut input)?;
        let base = word(&mut input)?;
        let full = match word(&mut input)? {
            0 => false,
            1 => true,
            _ => return Err(invalid()),
        };
        let count = word(&mut input)?;
        if !(1..=4096).contains(&count) || epoch == 0 || seq == 0 || (full && base != 0) {
            return Err(invalid());
        }
        #[cfg(any(
            test,
            all(windows, feature = "desktop"),
            all(
                feature = "desktop",
                any(target_os = "linux", target_os = "macos"),
                any(target_arch = "x86_64", target_arch = "aarch64")
            )
        ))]
        let mut parts = Vec::with_capacity(count as usize);
        let mut remaining = width * height;
        // A missing rectangle cannot be compensated by sending another one twice.
        let mut coverage = if full {
            vec![0u64; remaining.div_ceil(64) as usize]
        } else {
            vec![]
        };
        for _ in 0..count {
            let x = word(&mut input)?;
            let y = word(&mut input)?;
            let w = word(&mut input)?;
            let h = word(&mut input)?;
            let codec = word(&mut input)?;
            let len = word(&mut input)? as usize;
            if w == 0 || h == 0 || w > width || h > height || x > width - w || y > height - h {
                return Err(invalid());
            }
            remaining = remaining.checked_sub(w * h).ok_or_else(invalid)?;
            let data = take(&mut input, len)?;
            match codec {
                0 if len == (w * h * 4) as usize => {}
                1 if data.len() >= 45
                    && data.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")
                    && data[16..20] == w.to_be_bytes()
                    && data[20..24] == h.to_be_bytes()
                    && data[24] <= 8
                    && data.ends_with(b"\0\0\0\0IEND\xaeB\x60\x82") => {}
                _ => return Err(invalid()),
            }
            #[cfg(any(
                test,
                all(windows, feature = "desktop"),
                all(
                    feature = "desktop",
                    any(target_os = "linux", target_os = "macos"),
                    any(target_arch = "x86_64", target_arch = "aarch64")
                )
            ))]
            parts.push(Part {
                x,
                y,
                width: w,
                height: h,
                codec,
                data: bytes.slice_ref(data),
            });
            if full {
                for row in y..y + h {
                    let mut pos = row * width + x;
                    let end = pos + w;
                    while pos < end {
                        let n = (64 - pos % 64).min(end - pos);
                        let mask = (u64::MAX >> (64 - n)) << (pos % 64);
                        let slot = &mut coverage[(pos / 64) as usize];
                        if *slot & mask != 0 {
                            return Err(invalid());
                        }
                        *slot |= mask;
                        pos += n;
                    }
                }
            }
        }
        if !input.is_empty() || (full && remaining != 0) {
            return Err(invalid());
        }
        Ok(Self {
            epoch,
            seq,
            base,
            full,
            bytes,
            #[cfg(any(
                test,
                all(windows, feature = "desktop"),
                all(
                    feature = "desktop",
                    any(target_os = "linux", target_os = "macos"),
                    any(target_arch = "x86_64", target_arch = "aarch64")
                )
            ))]
            parts,
        })
    }
}

impl Frame {
    pub(crate) fn header(&self) -> super::flow::Header {
        super::flow::Header {
            epoch: self.epoch,
            seq: self.seq,
            base: self.base,
            full: self.full,
        }
    }
}

impl super::flow::Flow {
    pub(super) fn offer(&mut self, frame: &Frame) -> bool {
        self.offer_header(frame.header())
    }
}
