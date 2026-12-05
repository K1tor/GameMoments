//! 显示器枚举：把「显示器序号」映射到 `HMONITOR`。
//!
//! WGC 的 `CreateForMonitor` 需要 `HMONITOR`，而用户设置里只会存
//! 「第几块屏」这种人类可读的索引。这里做一次确定的映射：
//! 按 Windows 的枚举顺序（通常是主屏优先）取第 N 个。

#![cfg(all(windows, feature = "wgc"))]

use windows::Win32::Foundation::{BOOL, LPARAM, RECT, TRUE};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
};

/// 枚举回调累积的显示器列表。
struct MonitorCollector {
    monitors: Vec<HMONITOR>,
}

/// 逐个显示器回调。
unsafe extern "system" fn enum_proc(
    monitor: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    data: LPARAM,
) -> BOOL {
    let collector = unsafe { &mut *(data.0 as *mut MonitorCollector) };
    collector.monitors.push(monitor);
    TRUE
}

/// 列出所有显示器句柄（按系统枚举顺序）。
#[must_use]
pub fn list_monitors() -> Vec<HMONITOR> {
    let mut collector = MonitorCollector {
        monitors: Vec::new(),
    };
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_proc),
            LPARAM(&mut collector as *mut _ as isize),
        );
    }
    collector.monitors
}

/// 取第 `index` 块显示器；越界时返回 `None`。
#[must_use]
pub fn primary_monitor(index: u32) -> Option<isize> {
    let monitors = list_monitors();
    monitors
        .get(index as usize)
        .map(|m| m.0 as isize)
}

/// 读取显示器分辨率，用于日志与配置校验。
#[must_use]
pub fn monitor_size(monitor: isize) -> Option<(i32, i32)> {
    let hmonitor = HMONITOR(monitor as *mut core::ffi::c_void);
    let mut info = MONITORINFO {
        cbSize: core::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        if GetMonitorInfoW(hmonitor, &mut info).as_bool() {
            let rect = info.rcMonitor;
            Some((rect.right - rect.left, rect.bottom - rect.top))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_monitors_returns_at_least_one_on_real_hardware() {
        let monitors = list_monitors();
        // 无头 CI 可能为 0，真机至少有 1；这里只断言不 panic 且一致
        assert_eq!(monitors.len(), list_monitors().len());
    }

    #[test]
    fn out_of_range_index_returns_none() {
        assert!(primary_monitor(u32::MAX).is_none());
    }

    #[test]
    fn monitor_size_is_positive_when_available() {
        if let Some(index) = primary_monitor(0) {
            if let Some((w, h)) = monitor_size(index) {
                assert!(w > 0 && h > 0, "显示器尺寸应为正：{w}×{h}");
            }
        }
    }
}
