//! Windows Graphics Capture（WGC）真实实现。
//!
//! # 为什么用 WGC
//!
//! 提示词要求「零注入、通过操作系统标准外部捕获」。WGC 正是微软为此设计的 API：
//! 由 `dwm.exe` 在合成器侧把窗口画面送到我们创建的 `ID3D11Texture2D` 上，
//! **不进入游戏进程、不 Hook 任何图形 API**。
//!
//! # 与反作弊的关系
//!
//! WGC 是系统级 API，Anti-Cheat 能明确识别「有程序在捕获我的窗口」，
//! 但这是微软官方提供的合法能力，不是绕过保护。本实现：
//! * 不读游戏内存；
//! * 不注入 DLL；
//! * 不 Hook D3D/Vulkan。
//!
//! # 仅在 `wgc` feature 下编译
//!
//! 因为需要 Windows SDK 与 `windows` crate 的 WinRT 绑定，
//! 默认构建（非 Windows / 无 SDK 环境）不会拉入这些依赖。

#![cfg(all(windows, feature = "wgc"))]

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use gm_core::{Clock, SystemClock, Timestamp};
use windows::core::{Interface, Result as WinResult};
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

use crate::capture::{CaptureBackend, CaptureConfig, CaptureStats, CaptureTarget};

/// 帧池缓冲数量。3 是微软示例的推荐值：够覆盖采集与编码的相位差，
/// 又不至于显著增加显存占用（每帧 1920×1080×4 ≈ 8 MB）。
const FRAME_POOL_BUFFERS: i32 = 3;

/// D3D11 设备与上下文。
///
/// 封装在一起是因为它们的生命周期必须一致：上下文依赖设备，设备 drop 后上下文失效。
pub struct D3D11Context {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
}

impl D3D11Context {
    /// 创建硬件加速的 D3D11 设备。
    ///
    /// 带 `BGRA_SUPPORT`（WGC 要求）与 `VIDEO_SUPPORT`（硬件编码器需要）。
    pub fn new() -> WinResult<Self> {
        let mut device = None;
        let mut context = None;

        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
        }

        Ok(Self {
            device: device.expect("D3D11CreateDevice 成功时必须返回设备"),
            context: context.expect("D3D11CreateDevice 成功时必须返回上下文"),
        })
    }

    /// 包成 WinRT 的 `IDirect3DDevice`，WGC 的帧池需要这个类型。
    fn to_winrt_device(&self) -> WinResult<IDirect3DDevice> {
        let dxgi: IDXGIDevice = self.device.cast()?;
        unsafe {
            let inspectable = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?;
            inspectable.cast()
        }
    }

    /// 等待 GPU 完成所有挂起的命令。
    ///
    /// 停止捕获后调用：保证纹理在真正释放前不再被 GPU 引用，
    /// 避免「显存被驱动延迟回收」造成的假性泄漏。
    pub fn flush(&self) {
        unsafe {
            self.context.Flush();
        }
    }
}

/// 从窗口句柄创建 WGC 捕获项。
///
/// 需要 `IGraphicsCaptureItemInterop`——WinRT 类型无法直接由 HWND 构造，
/// 必须走这个 COM 互操作接口。
fn item_for_window(hwnd: isize) -> WinResult<GraphicsCaptureItem> {
    let factory: IGraphicsCaptureItemInterop =
        windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    unsafe {
        factory.CreateForWindow(
            windows::Win32::Foundation::HWND(hwnd as *mut core::ffi::c_void),
        )
    }
}

/// 从显示器句柄创建 WGC 捕获项。
fn item_for_monitor(hmonitor: isize) -> WinResult<GraphicsCaptureItem> {
    let factory: IGraphicsCaptureItemInterop =
        windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    unsafe { factory.CreateForMonitor(HMONITOR(hmonitor as *mut core::ffi::c_void)) }
}

/// WGC 捕获后端。
///
/// 持有：D3D11 设备、帧池、会话。
/// `stop()` 会**同步**逐个 `Close()`，这是「游戏退出不留僵尸显存」的关键。
pub struct WgcBackend {
    running: AtomicBool,
    stats: Mutex<CaptureStats>,
    /// 会话与帧池只在运行期间存在；`stop` 时置空即触发释放。
    session: Mutex<Option<GraphicsCaptureSession>>,
    frame_pool: Mutex<Option<Direct3D11FramePoolWrapper>>,
    /// D3D11 设备：必须持有到帧池释放之后，否则纹理句柄失效。
    d3d: Mutex<Option<D3D11Context>>,
    /// 目标配置（start 时确定，供重连使用）。
    active_config: Mutex<Option<CaptureConfig>>,
    /// 已采集的原始帧计数（用于统计与丢帧估算）。
    frames_seen: AtomicU64,
    started_at: Mutex<Option<Instant>>,
}

/// 帧池包装：`Direct3D11CaptureFramePool` 不是 `Send`，用 Mutex 隔离。
struct Direct3D11FramePoolWrapper {
    pool: Direct3D11CaptureFramePool,
    /// 帧池尺寸；分辨率变化时需要 `Recreate`。
    size: SizeInt32,
}

impl WgcBackend {
    /// 构造一个未启动的后端。
    pub fn new() -> Self {
        Self {
            running: AtomicBool::new(false),
            stats: Mutex::new(CaptureStats::default()),
            session: Mutex::new(None),
            frame_pool: Mutex::new(None),
            d3d: Mutex::new(None),
            active_config: Mutex::new(None),
            frames_seen: AtomicU64::new(0),
            started_at: Mutex::new(None),
        }
    }

    /// 探测当前系统是否支持 WGC。
    ///
    /// 判断依据：能否创建 D3D11 设备并拿到 WinRT 互操作对象。
    /// 老系统（Win10 1809 之前）或虚拟机里可能失败，此时应回退 DDA/GDI。
    pub fn is_supported() -> bool {
        D3D11Context::new().is_ok()
    }

    /// 设置捕获目标（必须在 `start` 之前调用）。
    ///
    /// 已运行时调用会被忽略并返回 `false`——改目标需要先 `stop`，
    /// 否则会留下「会话指向旧窗口、帧池按新尺寸」的不一致状态。
    pub fn set_target(&mut self, target: CaptureTarget) -> bool {
        if self.running.load(Ordering::Acquire) {
            return false;
        }
        if let Ok(mut slot) = self.active_config.lock() {
            let mut config = slot.clone().unwrap_or_default();
            config.target = target;
            *slot = Some(config);
            return true;
        }
        false
    }

    /// 设置完整配置（必须在 `start` 之前调用）。
    pub fn set_config(&mut self, config: CaptureConfig) -> bool {
        if self.running.load(Ordering::Acquire) {
            return false;
        }
        if let Ok(mut slot) = self.active_config.lock() {
            *slot = Some(config);
            return true;
        }
        false
    }

    /// 当前配置（未设置时为默认值）。
    #[must_use]
    pub fn config(&self) -> CaptureConfig {
        self.active_config
            .lock()
            .ok()
            .and_then(|c| c.clone())
            .unwrap_or_default()
    }

    /// 解析捕获目标到具体的捕获项。
    fn resolve_item(target: &CaptureTarget) -> Result<(GraphicsCaptureItem, SizeInt32), String> {
        let item = match target {
            CaptureTarget::Window { hwnd } => item_for_window(*hwnd as isize)
                .map_err(|e| format!("无法捕获窗口 0x{hwnd:X}：{e}"))?,
            CaptureTarget::Monitor { index } => {
                let hmonitor = super::monitor::primary_monitor(*index)
                    .ok_or_else(|| format!("找不到显示器 #{index}"))?;
                item_for_monitor(hmonitor).map_err(|e| format!("无法捕获显示器 #{index}：{e}"))?
            }
            CaptureTarget::Process { exe_name } => {
                let hwnd = super::process::find_main_window(exe_name)
                    .ok_or_else(|| format!("找不到 {exe_name} 的主窗口（游戏是否在前台？）"))?;
                item_for_window(hwnd)
                    .map_err(|e| format!("无法捕获 {exe_name} 的窗口：{e}"))?
            }
        };

        let size = item
            .Size()
            .map_err(|e| format!("读取捕获尺寸失败：{e}"))?;
        Ok((item, size))
    }
}

impl Default for WgcBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl CaptureBackend for WgcBackend {
    fn name(&self) -> &'static str {
        "WGC (Windows Graphics Capture)"
    }

    fn start(&mut self) -> Result<CaptureConfig, String> {
        if self.running.load(Ordering::Acquire) {
            // 幂等：已在运行就返回当前配置
            return Ok(self
                .active_config
                .lock()
                .ok()
                .and_then(|c| c.clone())
                .unwrap_or_default());
        }

        let config = self
            .active_config
            .lock()
            .ok()
            .and_then(|c| c.clone())
            .unwrap_or_default();

        let d3d = D3D11Context::new().map_err(|e| format!("D3D11 设备创建失败：{e}"))?;
        let winrt_device = d3d
            .to_winrt_device()
            .map_err(|e| format!("WinRT 设备包装失败：{e}"))?;

        let (item, size) = Self::resolve_item(&config.target)?;
        if size.Width <= 0 || size.Height <= 0 {
            return Err(format!(
                "捕获尺寸非法：{}×{}（目标窗口可能已最小化）",
                size.Width, size.Height
            ));
        }

        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            FRAME_POOL_BUFFERS,
            size,
        )
        .map_err(|e| format!("创建帧池失败：{e}"))?;

        let session = pool
            .CreateCaptureSession(&item)
            .map_err(|e| format!("创建捕获会话失败：{e}"))?;

        // 关闭黄色捕获边框（Win11 21H2+ 支持；旧系统返回错误属正常，不视为失败）
        let _ = session.SetIsBorderRequired(false);
        // 关闭采集鼠标指针（游戏内指针会干扰画面）
        let _ = session.SetIsCursorCaptureEnabled(false);

        session
            .StartCapture()
            .map_err(|e| format!("启动捕获失败：{e}"))?;

        // 保存会话与帧池，保持到 stop()
        if let Ok(mut slot) = self.session.lock() {
            *slot = Some(session);
        }
        if let Ok(mut slot) = self.frame_pool.lock() {
            *slot = Some(Direct3D11FramePoolWrapper { pool, size });
        }
        if let Ok(mut slot) = self.d3d.lock() {
            *slot = Some(d3d);
        }
        if let Ok(mut slot) = self.active_config.lock() {
            *slot = Some(config.clone());
        }
        if let Ok(mut slot) = self.started_at.lock() {
            *slot = Some(Instant::now());
        }

        self.running.store(true, Ordering::Release);
        tracing::info!(
            target_width = size.Width,
            target_height = size.Height,
            "WGC 捕获已启动"
        );

        Ok(config)
    }

    fn stop(&mut self) {
        // 幂等：重复调用不做事
        if !self.running.swap(false, Ordering::AcqRel) {
            return;
        }

        // 顺序很重要（漏掉任何一步都会留下僵尸显存）：
        //   1) 停会话——不再有新帧进入帧池
        //   2) 放帧池——3 个 D3D11 纹理归还显存
        //   3) flush 上下文——确保 GPU 不再引用那些纹理
        //   4) 最后才放设备
        if let Ok(mut slot) = self.session.lock() {
            if let Some(session) = slot.take() {
                // Close 会停止采集；即使失败也不影响后续释放
                let _ = session.Close();
            }
        }
        if let Ok(mut slot) = self.frame_pool.lock() {
            // 释放帧池 → 三个 D3D11 纹理一并归还显存
            *slot = None;
        }
        if let Ok(mut slot) = self.d3d.lock() {
            if let Some(context) = slot.as_ref() {
                context.flush();
            }
            *slot = None;
        }

        if let Ok(mut slot) = self.started_at.lock() {
            *slot = None;
        }
        if let Ok(mut stats) = self.stats.lock() {
            stats.effective_fps = 0.0;
        }

        tracing::info!("WGC 捕获已停止，显存纹理已释放");
    }

    fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    fn stats(&self) -> CaptureStats {
        self.stats
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default()
    }

    fn next_frame_info(&mut self) -> Result<Option<crate::capture::FrameInfo>, String> {
        // 这里只推进统计并返回元数据；真实的 GPU 纹理通过
        // `WgcBackend::try_acquire_frame` 获取（需要具体类型，不能走 trait 对象）。
        match self.try_acquire_frame()? {
            Some(frame) => Ok(Some(crate::capture::FrameInfo {
                width: frame.width,
                height: frame.height,
                captured_at: frame.captured_at,
            })),
            None => Ok(None),
        }
    }
}

/// 采集一帧（供编码线程调用）。
impl WgcBackend {
    /// 尝试取下一帧；无帧可用时返回 `None`（不是错误，WGC 本身是低频的）。
    ///
    /// 返回的纹理是 GPU 侧的 `ID3D11Texture2D`，调用方直接交给硬件编码器，
    /// 无需回读 CPU——这就是「零拷贝」。
    pub fn try_acquire_frame(&self) -> Result<Option<CapturedFrame>, String> {
        if !self.is_running() {
            return Ok(None);
        }

        let pool_guard = self.frame_pool.lock().map_err(|_| "帧池锁失效")?;
        let Some(wrapper) = pool_guard.as_ref() else {
            return Ok(None);
        };

        let frame = match wrapper.pool.TryGetNextFrame() {
            Ok(frame) => frame,
            // 无新帧是正常情况
            Err(_) => return Ok(None),
        };

        self.frames_seen.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut stats) = self.stats.lock() {
            stats.frames += 1;
        }

        let size = frame
            .ContentSize()
            .map_err(|e| format!("读取帧尺寸失败：{e}"))?;

        // 分辨率变化（游戏切窗口模式/改画质）后帧池尺寸不再匹配，
        // 必须重建，否则会持续拿到 0×0 或过期帧。
        if size.Width != wrapper.size.Width || size.Height != wrapper.size.Height {
            return Err(format!(
                "捕获尺寸变化（{}×{} → {}×{}），需要重建帧池",
                wrapper.size.Width, wrapper.size.Height, size.Width, size.Height
            ));
        }

        // 纹理本体交给调用方；frame 本身要保活到纹理用完
        let surface = frame
            .Surface()
            .map_err(|e| format!("读取帧表面失败：{e}"))?;
        let access: IDirect3DDxgiInterfaceAccess = surface
            .cast()
            .map_err(|e| format!("获取 DXGI 接口失败：{e}"))?;
        let texture = unsafe {
            access
                .GetInterface::<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D>()
                .map_err(|e| format!("获取 ID3D11Texture2D 失败：{e}"))?
        };

        Ok(Some(CapturedFrame {
            texture,
            width: size.Width as u32,
            height: size.Height as u32,
            captured_at: SystemClock.now(),
            // frame 必须在这里 drop 之后纹理才失效；因此把原始 frame 一并持有
            _frame: frame,
        }))
    }

    /// 按新尺寸重建帧池（分辨率变化时调用）。
    ///
    /// 不做这一步的话，改分辨率之后会一直收到错误而抓不到画面。
    pub fn resize(&self, new_size: SizeInt32) -> Result<(), String> {

        let d3d_guard = self.d3d.lock().map_err(|_| "设备锁失效")?;
        let Some(d3d) = d3d_guard.as_ref() else {
            return Err("D3D11 设备已释放".to_owned());
        };
        let winrt_device = d3d
            .to_winrt_device()
            .map_err(|e| format!("重建时包装设备失败：{e}"))?;

        let mut pool_guard = self.frame_pool.lock().map_err(|_| "帧池锁失效")?;
        let Some(wrapper) = pool_guard.as_mut() else {
            return Err("帧池已释放".to_owned());
        };

        wrapper
            .pool
            .Recreate(
                &winrt_device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                FRAME_POOL_BUFFERS,
                new_size,
            )
            .map_err(|e| format!("重建帧池失败：{e}"))?;
        wrapper.size = new_size;

        tracing::info!(
            width = new_size.Width,
            height = new_size.Height,
            "帧池已按新分辨率重建"
        );
        Ok(())
    }

    /// 采集统计（帧率、丢帧率）。
    pub fn take_stats(&self) -> CaptureStats {
        let mut stats = self.stats.lock().map(|s| s.clone()).unwrap_or_default();

        if let (Ok(started), true) = (self.started_at.lock(), self.is_running()) {
            if let Some(started) = *started {
                let elapsed = started.elapsed().as_secs_f64();
                if elapsed > 0.0 {
                    stats.effective_fps = stats.frames as f64 / elapsed;
                }
            }
        }
        stats
    }
}

/// 一帧已捕获的画面。
///
/// 纹理是 GPU 资源，**必须在下一次 `try_acquire_frame` 之前用完**
/// （帧池只有 3 个缓冲）。硬件编码器可以直接消费它。
pub struct CapturedFrame {
    /// D3D11 纹理（BGRA8）。
    pub texture: windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
    /// 帧宽。
    pub width: u32,
    /// 帧高。
    pub height: u32,
    /// 采集时刻。
    pub captured_at: Timestamp,
    /// 原始 WGC 帧对象：**drop 顺序有讲究**——
    /// 它必须在纹理之后释放，否则纹理句柄失效。
    _frame: windows::Graphics::Capture::Direct3D11CaptureFrame,
}

impl CapturedFrame {
    /// 帧面积（像素数），用于码率估算。
    #[must_use]
    pub fn pixel_count(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }
}

impl WgcBackend {
    /// 把一帧读回 CPU 内存（BGRA 字节流）。
    ///
    /// 这是「保底编码方案」的入口：读回后可以喂给外部 ffmpeg 的 stdin。
    /// 相比零拷贝直通编码器，多了一次显存→内存拷贝，但不需要 FFmpeg 开发头文件。
    pub fn read_frame_to_cpu(
        &self,
        reader: &mut crate::readback::TextureReader,
        frame: &CapturedFrame,
    ) -> Result<crate::readback::ReadBackFrame, String> {
        let d3d_guard = self.d3d.lock().map_err(|_| "D3D11 设备锁失效".to_owned())?;
        let Some(d3d) = d3d_guard.as_ref() else {
            return Err("D3D11 设备已释放".to_owned());
        };
        reader.read_back(&d3d.device, &d3d.context, &frame.texture, frame.width, frame.height)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_reports_name_and_initial_state() {
        let backend = WgcBackend::new();
        assert!(backend.name().contains("WGC"));
        assert!(!backend.is_running());
    }

    #[test]
    fn stop_is_idempotent_when_never_started() {
        let mut backend = WgcBackend::new();
        // 未启动时停止不应 panic
        backend.stop();
        backend.stop();
        assert!(!backend.is_running());
    }

    #[test]
    fn try_acquire_frame_returns_none_when_not_running() {
        let backend = WgcBackend::new();
        assert!(backend.try_acquire_frame().expect("不应报错").is_none());
    }

    #[test]
    fn is_supported_probe_does_not_panic() {
        // 结果取决于机器，但必须能安全返回
        let _ = WgcBackend::is_supported();
    }

    #[test]
    fn start_rejects_missing_window() {
        let mut backend = WgcBackend::new();
        if let Ok(mut config) = backend.active_config.lock() {
            config.replace(CaptureConfig {
                target: CaptureTarget::Window { hwnd: 0xDEAD_BEEF },
                ..CaptureConfig::default()
            });
        }
        // 无效句柄必须给出可读错误，而不是 panic
        let err = backend.start().unwrap_err();
        assert!(!err.is_empty());
        assert!(!backend.is_running(), "启动失败后不应处于运行态");
    }
}
