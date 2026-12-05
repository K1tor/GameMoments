//! WGC 窗口捕获冒烟：找一个真实窗口并尝试捕获。
//!
//! 整屏捕获在受限会话里常被拒绝（`E_ACCESSDENIED`），窗口捕获的限制不同。
//! 本程序用来判定当前环境能走哪条路。
//!
//! 用法：
//! ```text
//! cargo run --example wgc_window_smoke --features wgc
//! ```

#[cfg(all(windows, feature = "wgc"))]
mod real {
    use std::time::{Duration, Instant};

    use gm_capture::capture::{CaptureBackend, CaptureTarget};
    use gm_capture::WgcBackend;

    pub fn run() {
        println!("=== WGC 窗口捕获冒烟 ===\n");

        let candidates = [
            "explorer.exe",
            "msedge.exe",
            "notepad.exe",
            "cs2.exe",
            "Code.exe",
            "WindowsTerminal.exe",
        ];

        let mut found = None;
        for exe in candidates {
            let pid = gm_capture::process::find_pid(exe);
            let hwnd = gm_capture::process::find_main_window(exe);
            match (pid, hwnd) {
                (Some(pid), Some(hwnd)) => {
                    println!("✓ {exe}: PID {pid}, HWND 0x{hwnd:X}");
                    if found.is_none() {
                        found = Some(exe);
                    }
                }
                (Some(pid), None) => {
                    println!("- {exe}: PID {pid} 运行中，但无可捕获的可见主窗口")
                }
                _ => println!("- {exe}: 当前进程看不到它（受限进程视图或未运行）"),
            }
        }

        let Some(exe_name) = found else {
            println!("\n✗ 没有找到可捕获的窗口。");
            println!("\n可能原因：");
            println!("  1. 本进程的进程视图受限，看不到其他会话的进程；");
            println!("  2. 目标进程没有可见的顶层窗口；");
            println!("  3. 目标进程正在启动中，窗口尚未创建。");
            return;
        };

        println!("\n尝试捕获 {exe_name}…");
        let mut backend = WgcBackend::new();
        backend.set_target(CaptureTarget::Process {
            exe_name: exe_name.to_owned(),
        });

        match backend.start() {
            Ok(config) => {
                println!("✓ 启动成功，目标：{}", config.target.label());

                println!("\n抓帧 1 秒…");
                let deadline = Instant::now() + Duration::from_secs(1);
                let mut frames = 0u32;
                let mut size = None;
                while Instant::now() < deadline {
                    match backend.try_acquire_frame() {
                        Ok(Some(frame)) => {
                            frames += 1;
                            size.get_or_insert((frame.width, frame.height));
                            std::thread::sleep(Duration::from_millis(16));
                        }
                        Ok(None) => std::thread::sleep(Duration::from_millis(4)),
                        Err(err) => {
                            println!("  ! {err}");
                            std::thread::sleep(Duration::from_millis(20));
                        }
                    }
                }
                println!("抓到 {frames} 帧");
                if let Some((w, h)) = size {
                    println!("分辨率：{w}×{h}");
                }
                backend.stop();
                println!("✓ 已停止并释放");
            }
            Err(err) => println!("✗ 窗口捕获失败：{err}"),
        }
    }
}

fn main() {
    #[cfg(all(windows, feature = "wgc"))]
    real::run();

    #[cfg(not(all(windows, feature = "wgc")))]
    println!(
        "本示例需要 Windows 且启用 wgc feature：\n  cargo run --example wgc_window_smoke --features wgc"
    );
}
