//! Browser compositor. Frame ordering, full coverage and PNG decoding are checked
//! by the host before presentation. The Wasm boundary rechecks every GPU write.
#[cfg(target_arch = "wasm32")]
mod gpu;

#[cfg(any(test, target_arch = "wasm32"))]
#[derive(Clone, Copy)]
struct Size {
    width: u32,
    height: u32,
}

#[cfg(any(test, target_arch = "wasm32"))]
impl Size {
    fn valid(self) -> bool {
        (200..=8192).contains(&self.width)
            && (200..=8192).contains(&self.height)
            && self.width * self.height <= 16_777_216
    }

    fn accepts(self, x: u32, y: u32, w: u32, h: u32, bytes: usize) -> bool {
        w > 0 && h > 0 && w <= self.width && h <= self.height
            && x <= self.width - w && y <= self.height - h
            && bytes == (w * h * 4) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_and_upload_bounds() {
        let hd = Size { width: 1920, height: 1080 };
        assert!(hd.valid());
        assert!(hd.accepts(1792, 1024, 128, 56, 128 * 56 * 4));
        assert!(!hd.accepts(1793, 1024, 128, 56, 128 * 56 * 4));
        assert!(!hd.accepts(u32::MAX, 0, 2, 1, 8));
        assert!(!hd.accepts(0, 0, 1, 1, 3));
        assert!(!hd.accepts(0, 0, 0, 1, 0));
        assert!(!Size { width: 8192, height: 8192 }.valid());
        assert!(!Size { width: u32::MAX, height: 768 }.valid());
        assert!(Size { width: 4096, height: 4096 }.valid());
    }
}
