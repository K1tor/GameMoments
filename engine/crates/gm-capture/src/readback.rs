//! GPU 纹理 → CPU 像素：`D3D11_USAGE_STAGING` 读回。
//!
//! # 为什么需要这一步
//!
//! WGC 给我们的 `ID3D11Texture2D` 是 **GPU 显存里的纹理**，CPU 无法直接读它的像素。
//! 要把它喂给外部 `ffmpeg.exe` 的 stdin，必须先读回系统内存。
//!
//! # 为什么用 STAGING 而不是 Map 默认纹理
//!
//! D3D11 规定：只有 `D3D11_USAGE_STAGING` 且 `CPU_ACCESS_READ` 的纹理才能 `Map`。
//! WGC 的帧纹理带 `D3D11_USAGE_DEFAULT`，直接 `Map` 会返回 `E_INVALIDARG`。
//! 因此流程必须是：
//!
//! ```text
//!   源纹理（DEFAULT，GPU）
//!        │ CopyResource
//!        ▼
//!   暂存纹理（STAGING，CPU 可读）  ← 这个可以 Map
//!        │ Map(READ)
//!        ▼
//!   BGRA 字节流 → ffmpeg stdin
//! ```
//!
//! # 两个性能注意点
//!
//! 1. **暂存纹理要复用**，不能每帧新建——每帧创建/销毁一次 1080p 纹理约 8 MB，
//!    60fps 下就是每秒 480 MB 的分配压力。这里按尺寸缓存，尺寸变了才重建。
//! 2. **`CopyResource` 是同步的**，会等 GPU 完成。对本场景（游戏已渲染完这一帧）
//!    影响不大，但不要在同一帧里重复调用。

#![cfg(all(windows, feature = "wgc"))]

use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};

/// 一次读回的结果：BGRA 字节流与行距。
///
/// **行距（stride）不等于宽度 × 4**：D3D11 会把每行对齐到 256 字节边界，
/// 1920 宽时正好是 1920×4=7680（256 的整数倍），但 1366 宽时
/// 5464 会被补齐到 5632。直接把这段内存当连续像素喂给 ffmpeg 会得到
/// 倾斜的斜杠画面——这是最经典的「读回后画面歪了」的原因。
#[derive(Debug)]
pub struct ReadBackFrame {
    /// BGRA 像素数据（已按行去除 padding，宽度 × 4 连续排列）。
    pub bytes: Vec<u8>,
    /// 帧宽。
    pub width: u32,
    /// 帧高。
    pub height: u32,
}

impl ReadBackFrame {
    /// 期望的紧凑字节数（宽 × 高 × 4）。
    #[must_use]
    pub fn expected_len(&self) -> usize {
        self.width as usize * self.height as usize * 4
    }

    /// 数据是否符合紧凑布局。
    #[must_use]
    pub fn is_tightly_packed(&self) -> bool {
        self.bytes.len() == self.expected_len()
    }
}

/// 纹理读回器：缓存暂存纹理，避免每帧重新分配。
pub struct TextureReader {
    /// 缓存的暂存纹理（与源尺寸匹配时复用）。
    staging: Option<ID3D11Texture2D>,
    /// 缓存纹理的尺寸。
    staging_size: (u32, u32),
    /// 复用的像素缓冲，避免每帧分配。
    buffer: Vec<u8>,
    /// 统计：累计读回帧数。
    frames_read: u64,
    /// 统计：累计读回字节。
    bytes_read: u64,
}

impl TextureReader {
    /// 构造。
    #[must_use]
    pub fn new() -> Self {
        Self {
            staging: None,
            staging_size: (0, 0),
            buffer: Vec::new(),
            frames_read: 0,
            bytes_read: 0,
        }
    }

    /// 累计读回帧数。
    #[must_use]
    pub fn frames_read(&self) -> u64 {
        self.frames_read
    }

    /// 累计读回字节。
    #[must_use]
    pub fn bytes_read(&self) -> u64 {
        self.bytes_read
    }

    /// 把 GPU 纹理读回 CPU 内存。
    ///
    /// `source` 是 WGC 给的那帧纹理；`device`/`context` 来自同一个 D3D11 设备。
    ///
    /// 返回**拥有所有权**的 [`ReadBackFrame`]（内部缓冲不借用 `self`），
    /// 这样调用方可以在持有帧的同时继续使用 reader。
    pub fn read_back(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        source: &ID3D11Texture2D,
        width: u32,
        height: u32,
    ) -> Result<ReadBackFrame, String> {
        if width == 0 || height == 0 {
            return Err(format!("纹理尺寸非法：{width}×{height}"));
        }

        // ① 确保暂存纹理与源尺寸匹配（尺寸变化时重建）
        self.ensure_staging(device, width, height)?;

        // 先在局部变量里取出纹理引用，避免与后续可变借用冲突
        let staging = self
            .staging
            .as_ref()
            .ok_or_else(|| "暂存纹理未就绪".to_owned())?
            .clone();

        // ② 显存 → 暂存（GPU 内部拷贝）
        unsafe {
            context.CopyResource(&staging, source);
        }

        // ③ Map 到 CPU 地址空间
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| format!("Map 暂存纹理失败：{e}"))?;
        }

        // ④ 拷贝出去并按行去 padding
        let bytes = self.copy_rows(&mapped, width, height);

        unsafe {
            context.Unmap(&staging, 0);
        }

        let bytes = bytes?;
        let frame = ReadBackFrame {
            bytes,
            width,
            height,
        };

        self.frames_read += 1;
        self.bytes_read += frame.bytes.len() as u64;
        Ok(frame)
    }

    /// 确保暂存纹理存在且尺寸正确。
    fn ensure_staging(
        &mut self,
        device: &ID3D11Device,
        width: u32,
        height: u32,
    ) -> Result<(), String> {
        if self.staging.is_some() && self.staging_size == (width, height) {
            return Ok(());
        }

        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            // 关键：STAGING + CPU 可读，否则 Map 会失败
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };

        let mut texture: Option<ID3D11Texture2D> = None;
        unsafe {
            device
                .CreateTexture2D(&desc, None, Some(&mut texture))
                .map_err(|e| format!("创建暂存纹理失败（{width}×{height}）：{e}"))?;
        }

        self.staging = texture;
        self.staging_size = (width, height);
        tracing::debug!(width, height, "暂存纹理已创建");
        Ok(())
    }

    /// 拷贝 Map 出来的内存，按行去掉 padding。
    ///
    /// 返回拥有所有权的字节向量（从复用缓冲里换出），避免借用冲突。
    fn copy_rows(
        &mut self,
        mapped: &D3D11_MAPPED_SUBRESOURCE,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, String> {
        let row_bytes = width as usize * 4;
        let stride = mapped.RowPitch as usize;

        if mapped.pData.is_null() {
            return Err("Map 返回空指针".to_owned());
        }
        if stride < row_bytes {
            return Err(format!(
                "行距异常：stride={stride} 小于每行字节 {row_bytes}"
            ));
        }

        let total = row_bytes * height as usize;
        self.buffer.resize(total, 0);

        // 逐行拷贝：stride 可能大于 row_bytes，直接整块拷贝会得到错位画面
        unsafe {
            let src_base = mapped.pData.cast::<u8>();
            for row in 0..height as usize {
                let src = src_base.add(row * stride);
                let dst = self.buffer.as_mut_ptr().add(row * row_bytes);
                std::ptr::copy_nonoverlapping(src, dst, row_bytes);
            }
        }

        Ok(std::mem::take(&mut self.buffer))
    }

    /// 释放暂存纹理（停止捕获时调用，归还显存）。
    pub fn release(&mut self) {
        self.staging = None;
        self.staging_size = (0, 0);
        self.buffer = Vec::new();
    }

    /// 当前暂存纹理占用的近似字节数。
    #[must_use]
    pub fn staging_bytes(&self) -> u64 {
        let (w, h) = self.staging_size;
        u64::from(w) * u64::from(h) * 4
    }
}

impl Default for TextureReader {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for TextureReader {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_reader_has_no_staging_texture() {
        let reader = TextureReader::new();
        assert_eq!(reader.staging_bytes(), 0);
        assert_eq!(reader.frames_read(), 0);
        assert_eq!(reader.bytes_read(), 0);
    }

    #[test]
    fn release_clears_staging() {
        let mut reader = TextureReader::new();
        reader.staging_size = (1920, 1080);
        assert!(reader.staging_bytes() > 0);
        reader.release();
        assert_eq!(reader.staging_bytes(), 0);
    }

    #[test]
    fn read_back_frame_reports_packing_correctly() {
        let tight = ReadBackFrame {
            bytes: vec![0u8; 640 * 480 * 4],
            width: 640,
            height: 480,
        };
        assert!(tight.is_tightly_packed());
        assert_eq!(tight.expected_len(), 640 * 480 * 4);

        let padded = ReadBackFrame {
            bytes: vec![0u8; 100],
            width: 640,
            height: 480,
        };
        assert!(!padded.is_tightly_packed());
    }

    #[test]
    fn stride_padding_math_is_correct() {
        // 这是「画面歪了」的根因：行距 != 宽度×4
        // 1920 宽：1920*4 = 7680，是 256 的整数倍 → 无 padding
        assert_eq!(1920usize * 4 % 256, 0);
        // 1366 宽：1366*4 = 5464，不是 256 的倍数 → D3D11 会补齐到 5632
        assert_ne!(1366usize * 4 % 256, 0);
        let padded = (1366usize * 4).div_ceil(256) * 256;
        assert_eq!(padded, 5632);
        // 若按 stride 整块拷贝，会多出 (5632-5464)×height 字节的垃圾
        assert!(padded > 1366usize * 4);
    }
}
