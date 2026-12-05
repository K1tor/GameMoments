//! 进程与窗口查找：把「`cs2.exe`」映射到主窗口 `HWND`。
//!
//! # 为什么不用 `EnumWindows` + 标题匹配
//!
//! 标题会变（对局中显示地图名、暂停时显示菜单），按标题匹配必然抓空。
//! 正确做法是**按进程 ID 匹配**：先由进程名拿到 PID，再找属于该 PID 的
//! 顶层可见窗口。这样即使窗口标题变化也不受影响。
//!
//! 注意：这里只读取进程的 PID 与窗口归属，**不读进程内存**。

#![cfg(all(windows, feature = "wgc"))]

use windows::Win32::Foundation::{BOOL, HWND, LPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowThreadProcessId, IsWindowVisible,
};

/// 查找上下文。
struct WindowSearch {
    /// 目标 PID。
    target_pid: u32,
    /// 找到的窗口。
    found: Option<isize>,
}

/// 顶层窗口回调。
unsafe extern "system" fn enum_windows_proc(window: HWND, data: LPARAM) -> BOOL {
    let search = unsafe { &mut *(data.0 as *mut WindowSearch) };

    // 只要可见的顶层窗口
    if !unsafe { IsWindowVisible(window).as_bool() } {
        return BOOL(1); // 继续枚举
    }

    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(window, Some(&mut pid));
    }

    if pid == search.target_pid {
        search.found = Some(window.0 as isize);
        return BOOL(0); // 已找到，停止枚举
    }

    BOOL(1)
}

/// 按进程名查找主窗口句柄。
///
/// 返回 `None` 表示进程未运行、或它还没有创建可见窗口（游戏启动中）。
#[must_use]
pub fn find_main_window(exe_name: &str) -> Option<isize> {
    let pid = find_pid(exe_name)?;

    let mut search = WindowSearch {
        target_pid: pid,
        found: None,
    };
    unsafe {
        let _ = EnumWindows(Some(enum_windows_proc), LPARAM(&mut search as *mut _ as isize));
    }
    search.found
}

/// 按进程名查 PID。
///
/// # 为什么不用 `tasklist /FI`
///
/// 实测（Rust 以 argv 数组直接调用 `tasklist.exe` 时）：
/// `/FI "IMAGENAME eq explorer.exe"` 会返回
/// `INFO: No tasks are running...`，而同样的命令在 shell 里能正常过滤。
/// 过滤器的引号/分词在不同调用上下文里行为不一致，因此本实现**不用过滤器**：
/// 直接取完整 CSV 列表（`/FO CSV /NH`），再在内存里比对。
///
/// 代价是一次约 40 行的解析（< 1 ms），换来跨环境一致性——
/// 对「游戏启动瞬间探测进程」这种关键路径，可靠性比省那点开销重要得多。
#[must_use]
pub fn find_pid(exe_name: &str) -> Option<u32> {
    let output = std::process::Command::new("tasklist")
        .args(["/FO", "CSV", "/NH"])
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let text = String::from_utf8_lossy(&output.stdout);
    parse_tasklist_csv(&text, exe_name)
}

/// 从 `tasklist /FO CSV` 的输出里解析出指定进程名的第一个 PID。
///
/// CSV 行形如：`"explorer.exe","13944","Console","1","219,428 K"`
/// 注意第五个字段含逗号（内存），因此不能简单按逗号切分——按 `","` 切才对。
#[must_use]
pub fn parse_tasklist_csv(text: &str, exe_name: &str) -> Option<u32> {
    for line in text.lines() {
        let line = line.trim();
        // 跳过空行与 INFO 提示行
        if line.is_empty() || !line.starts_with('"') {
            continue;
        }

        // 按 `","` 切分，再剥掉首尾残留的引号
        let fields: Vec<&str> = line.split("\",\"").collect();
        if fields.len() < 2 {
            continue;
        }

        let name = fields[0].trim_matches('"').trim();
        if !name.eq_ignore_ascii_case(exe_name) {
            continue;
        }

        if let Ok(pid) = fields[1].trim_matches('"').trim().parse::<u32>() {
            return Some(pid);
        }
    }
    None
}

/// 进程是否在运行。
#[must_use]
pub fn is_process_running(exe_name: &str) -> bool {
    find_pid(exe_name).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 真实 `tasklist /FO CSV /NH` 的输出样本（含内存字段里的逗号）。
    const SAMPLE: &str = r#""System Idle Process","0","Services","0","8 K"
"System","4","Services","0","5,844 K"
"explorer.exe","13944","Console","1","219,428 K"
"notepad.exe","22100","Console","1","12,345 K"
"#;

    #[test]
    fn parses_pid_from_real_csv_output() {
        assert_eq!(parse_tasklist_csv(SAMPLE, "explorer.exe"), Some(13944));
        assert_eq!(parse_tasklist_csv(SAMPLE, "notepad.exe"), Some(22100));
    }

    #[test]
    fn parsing_is_case_insensitive() {
        assert_eq!(parse_tasklist_csv(SAMPLE, "EXPLORER.EXE"), Some(13944));
        assert_eq!(parse_tasklist_csv(SAMPLE, "Explorer.Exe"), Some(13944));
    }

    #[test]
    fn memory_field_with_commas_does_not_break_parsing() {
        // 关键回归：第五字段是 "5,844 K" / "219,428 K"，
        // 若按普通逗号切分会把字段错位，导致 PID 解析成内存值。
        let pid = parse_tasklist_csv(SAMPLE, "System").expect("System 应能解析");
        assert_eq!(pid, 4, "PID 必须是 4，而不是被逗号切碎的某个片段");
    }

    #[test]
    fn missing_process_returns_none() {
        assert_eq!(parse_tasklist_csv(SAMPLE, "cs2.exe"), None);
    }

    #[test]
    fn info_lines_are_ignored() {
        let with_info = format!(
            "INFO: No tasks are running which match the specified criteria.\r\n{SAMPLE}"
        );
        assert_eq!(parse_tasklist_csv(&with_info, "explorer.exe"), Some(13944));
    }

    #[test]
    fn empty_and_malformed_lines_are_skipped() {
        let messy = "\n\n\"weird\",\"not_a_number\",\"x\"\n\"explorer.exe\",\"13944\"\n";
        assert_eq!(parse_tasklist_csv(messy, "explorer.exe"), Some(13944));
    }

    #[test]
    fn find_pid_returns_none_for_bogus_process() {
        assert!(find_pid("definitely_not_a_real_process_xyz.exe").is_none());
    }

    #[test]
    fn is_process_running_is_false_for_bogus() {
        assert!(!is_process_running("definitely_not_a_real_process_xyz.exe"));
    }

    #[test]
    fn find_pid_finds_a_known_system_process() {
        // 这是发现 `/FI` 过滤器 bug 的那个真实场景：
        // 完整列表解析之后，explorer.exe 应当能被找到。
        // 服务/无桌面会话下可能确实没有，因此只断言「不 panic 且自洽」。
        let found = find_pid("explorer.exe");
        if let Some(pid) = found {
            assert!(pid > 0, "PID 必须为正：{pid}");
            assert!(is_process_running("explorer.exe"));
        }
    }

    #[test]
    fn find_pid_rejects_empty_name() {
        assert!(find_pid("").is_none());
    }
}
