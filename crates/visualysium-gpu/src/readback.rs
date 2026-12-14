//! Checked, bounded row layouts and map ownership shared by the diagnostic executor.
#[derive(Debug, Clone, Copy)]
pub struct RgbaLayout {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub size: u64,
}
impl RgbaLayout {
    pub fn new(width: u32, height: u32, budget: u64) -> Result<Self, String> {
        if width == 0 || height == 0 {
            return Err("zero extent".into());
        }
        let row = width.checked_mul(4).ok_or("row overflow")?;
        let alignment = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let stride =
            row.checked_add(alignment - 1).ok_or("stride overflow")? / alignment * alignment;
        let size = u64::from(stride)
            .checked_mul(u64::from(height))
            .ok_or("size overflow")?;
        if size > budget || size > usize::MAX as u64 {
            return Err("readback budget exceeded".into());
        }
        Ok(Self {
            width,
            height,
            stride,
            size,
        })
    }
    pub fn strip(&self, bytes: &[u8]) -> Result<Vec<u8>, String> {
        if bytes.len() as u64 != self.size {
            return Err("mapped size mismatch".into());
        }
        let mut out = Vec::with_capacity(self.width as usize * self.height as usize * 4);
        for row in bytes.chunks_exact(self.stride as usize) {
            let end = self.width as usize * 4;
            if row[end..].iter().any(|v| *v != 0) {
                return Err("nonzero transfer padding".into());
            }
            out.extend_from_slice(&row[..end]);
        }
        Ok(out)
    }
}
/// The owned buffer remains pinned until the callback completes and its view is dropped.
/// A mutable executor serializes this single staging slot (below the three-slot ceiling).
pub fn mapped_bytes(device: &wgpu::Device, buffer: &wgpu::Buffer) -> Result<Vec<u8>, String> {
    with_mapped_bytes(device, buffer, <[u8]>::to_vec)
}

pub(crate) fn with_mapped_bytes<T>(
    device: &wgpu::Device,
    buffer: &wgpu::Buffer,
    read: impl FnOnce(&[u8]) -> T,
) -> Result<T, String> {
    let (send, recv) = std::sync::mpsc::sync_channel(1);
    buffer
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |result| {
            let _ = send.send(result);
        });
    let _ = device.poll(wgpu::Maintain::Wait);
    recv.recv()
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    let bytes = read(&buffer.slice(..).get_mapped_range());
    buffer.unmap();
    Ok(bytes)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rows_are_aligned_bounded_and_padding_is_checked() {
        for width in [1, 63, 64, 65, 257] {
            let l = RgbaLayout::new(width, 3, 8192).unwrap();
            assert_eq!(l.stride % 256, 0);
            let mut data = vec![0; l.size as usize];
            for row in data.chunks_exact_mut(l.stride as usize) {
                row[..width as usize * 4].fill(7);
            }
            assert_eq!(l.strip(&data).unwrap(), vec![7; width as usize * 3 * 4]);
            if l.stride > width * 4 {
                data[width as usize * 4] = 1;
                assert!(l.strip(&data).is_err());
            }
        }
        assert!(RgbaLayout::new(0, 1, 256).is_err());
        assert!(RgbaLayout::new(u32::MAX, 1, u64::MAX).is_err());
        assert!(RgbaLayout::new(65, 2, 1023).is_err());
    }
}
