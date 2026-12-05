//! WGC 真机冒烟：实际启动捕获并抓帧。
//!
//! 这个程序不是单元测试，因为它需要真实桌面会话——CI 上通常没有显卡/显示器。
//!
//! 用法：
//! ```text
//! cargo run --example wgc_smoke --features wgc
//! ```

#[cfg(all(windows, feature = "wgc"))]
mod real {
    use std::time::{Duration, Instant};

    use gm_capture::capture::{CaptureBackend, CaptureTarget};
    use gm_capture::{EncoderProbe, WgcBackend};

    pub fn run() {
        println!("=== WGC 真机冒烟 ===\n");

        // ① 环境支持性
        if !WgcBackend::is_supported() {
            println!("✗ 当前环境不支持 WGC（无显卡或远程会话），跳过后续步骤。");
            return;
        }
        println!("✓ WGC 可用");

        // ② 显示器枚举
        let count = gm_capture::monitor::list_monitors().len();
        println!("\n显示器数量：{count}");
        for index in 0..count {
            if let Some((w, h)) = gm_capture::monitor::primary_monitor(index as u32)
                .and_then(gm_capture::monitor::monitor_size)
            {
                println!("  #{index}: {w}×{h}");
            }
        }

        // ③ 编码器探测
        println!("\n编码器探测：");
        let probe = EncoderProbe::new();
        if probe.ffmpeg_available() {
            match probe.probe() {
                Ok(caps) => {
                    println!("  {}", caps.summary());
                    println!("  选中：{}", caps.selected.label());
                    for note in caps.notes.iter().take(6) {
                        println!("  说明：{note}");
                    }
                }
                Err(err) => println!("  探测失败：{err}"),
            }
        } else {
            println!("  ffmpeg 不在 PATH 中，跳过");
        }

        // ④ 真实启动捕获
        println!("\n启动捕获（显示器 #0）…");
        let mut backend = WgcBackend::new();
        backend.set_target(CaptureTarget::Monitor { index: 0 });

        let started = Instant::now();
        match backend.start() {
            Ok(config) => {
                println!("✓ 捕获已启动（耗时 {:?}）", started.elapsed());
                println!("  目标：{}", config.target.label());
            }
            Err(err) => {
                println!("✗ 启动失败：{err}");
                println!("\n若错误为「没有权限捕获该显示器」，说明本进程运行在受限会话；");
                println!("在用户登录的真实桌面里运行不受此限。");
                return;
            }
        }

        // ⑤ 抓帧 2 秒
        println!("\n抓取真实帧（2 秒）…");
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut frames = 0u32;
        let mut first_size = None;
        let mut errors = 0u32;

        while Instant::now() < deadline {
            match backend.try_acquire_frame() {
                Ok(Some(frame)) => {
                    frames += 1;
                    if first_size.is_none() {
                        first_size = Some((frame.width, frame.height));
                        println!(
                            "  首帧：{}×{}（{} 万像素）",
                            frame.width,
                            frame.height,
                            frame.pixel_count() / 10_000
                        );
                    }
                    std::thread::sleep(Duration::from_millis(16));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(4)),
                Err(err) => {
                    errors += 1;
                    if errors <= 3 {
                        println!("  ! 抓帧错误：{err}");
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }

        println!(
            "\n抓帧结果：{frames} 帧 / 2 秒 ≈ {:.0} fps（错误 {errors} 次）",
            frames as f64 / 2.0
        );
        if frames == 0 {
            println!("✗ 没有抓到任何帧");
        } else if frames < 30 {
            println!("! 帧数偏低");
        } else {
            println!("✓ 帧率正常");
        }

        // ⑥ 统计
        let stats = backend.take_stats();
        println!(
            "\n统计：累计 {} 帧，有效帧率 {:.1} fps",
            stats.frames, stats.effective_fps
        );

        // ⑦ 停止并验证释放
        println!("\n停止捕获…");
        let stop_started = Instant::now();
        backend.stop();
        println!("✓ 已停止（耗时 {:?}）", stop_started.elapsed());
        println!(
            "  运行状态：{}",
            if backend.is_running() {
                "仍在运行 ✗"
            } else {
                "已停止 ✓"
            }
        );

        // ⑧ 幂等性
        backend.stop();
        println!("✓ 重复停止不报错（幂等）");

        // ⑨ 重启验证
        print!("\n重启验证…");
        backend.set_target(CaptureTarget::Monitor { index: 0 });
        match backend.start() {
            Ok(_) => {
                println!("✓ 成功（说明显存与设备确实被释放）");
                let mut restarted = 0u32;
                let restart_deadline = Instant::now() + Duration::from_millis(800);
                while Instant::now() < restart_deadline {
                    if let Ok(Some(_)) = backend.try_acquire_frame() {
                        restarted += 1;
                    }
                    std::thread::sleep(Duration::from_millis(16));
                }
                println!("  重启后抓到 {restarted} 帧");
                backend.stop();
            }
            Err(err) => println!("✗ 重启失败：{err}"),
        }

        println!("\n=== 冒烟结束 ===");
    }
}

fn main() {
    #[cfg(all(windows, feature = "wgc"))]
    real::run();

    #[cfg(not(all(windows, feature = "wgc")))]
    println!("本示例需要 Windows 且启用 wgc feature：\n  cargo run --example wgc_smoke --features wgc");
}
