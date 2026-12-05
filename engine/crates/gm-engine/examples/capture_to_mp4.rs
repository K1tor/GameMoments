//! 全链路真机验证：WGC 捕获 → STAGING 读回 → ffmpeg stdin → MP4。
//!
//! 这是保底方案的端到端验证。它会真的录一段视频文件出来，并用 ffprobe 检查。
//!
//! 用法（从 engine/ 目录）：
//! ```text
//! cargo run --example capture_to_mp4 --features wgc
//! ```

#[cfg(all(windows, feature = "wgc"))]
mod real {
    use std::time::{Duration, Instant};

    use gm_capture::capture::{CaptureBackend, CaptureTarget};
    use gm_capture::{EncoderProbe, TextureReader, WgcBackend};
    use gm_engine::pipeline::{EncoderPipeline, PipelineConfig};
    use gm_engine::locate_ffmpeg;

    pub fn run() {
        println!("=== WGC → ffmpeg 全链路验证 ===\n");

        // ① 环境
        if !WgcBackend::is_supported() {
            println!("✗ 当前环境不支持 WGC");
            return;
        }
        let Some(ffmpeg) = locate_ffmpeg(None) else {
            println!("✗ 没找到 ffmpeg");
            return;
        };
        println!("✓ ffmpeg：{}", ffmpeg.path.display());

        // ② 编码器选型（含真实编码验证）
        let probe = EncoderProbe::with_ffmpeg(&ffmpeg.path);
        let caps = match probe.probe() {
            Ok(c) => c,
            Err(e) => {
                println!("✗ 编码器探测失败：{e}");
                return;
            }
        };
        println!("✓ 编码器：{}（硬件：{}）", caps.selected.label(), caps.using_hardware());

        // ③ 启动捕获
        let target = match std::env::var("GM_CAPTURE_TARGET") {
            Ok(name) if name.starts_with("monitor:") => {
                let index = name[8..].parse().unwrap_or(0);
                println!("\n捕获目标：显示器 #{index}");
                CaptureTarget::Monitor { index }
            }
            Ok(name) if name.starts_with("process:") => {
                let exe = name[8..].to_owned();
                println!("\n捕获目标：进程 {exe}");
                CaptureTarget::Process { exe_name: exe }
            }
            Ok(name) if name.starts_with("window:") => {
                let hwnd = u64::from_str_radix(&name[7..], 16).unwrap_or(0);
                println!("\n捕获目标：窗口 0x{hwnd:X}");
                CaptureTarget::Window { hwnd }
            }
            _ => {
                println!("\n捕获目标：显示器 #0（可用 GM_CAPTURE_TARGET 覆盖）");
                CaptureTarget::Monitor { index: 0 }
            }
        };

        let mut backend = WgcBackend::new();
        backend.set_target(target);
        let started = Instant::now();
        if let Err(err) = backend.start() {
            println!("✗ 启动失败：{err}");
            println!("\n提示：整屏捕获在受限会话里会被拒绝（E_ACCESSDENIED）。");
            println!("可以试窗口/进程捕获：");
            println!("  GM_CAPTURE_TARGET=process:explorer.exe cargo run --example capture_to_mp4 --features wgc");
            return;
        }
        println!("✓ 捕获已启动（{:?}）", started.elapsed());

        // ④ 取首帧，拿到真实分辨率
        println!("\n等待首帧…");
        let mut reader = TextureReader::new();
        let mut first: Option<(u32, u32, Vec<u8>)> = None;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && first.is_none() {
            match backend.try_acquire_frame() {
                Ok(Some(frame)) => {
                    let (w, h) = (frame.width, frame.height);
                    // 读回需要设备与上下文：WGC 后端内部持有，这里用公共接口
                    match backend.read_frame_to_cpu(&mut reader, &frame) {
                        Ok(pixels) => {
                            println!("✓ 首帧读回成功：{w}×{h}（{} 字节）", pixels.bytes.len());
                            first = Some((w, h, pixels.bytes));
                        }
                        Err(err) => {
                            println!("✗ 读回失败：{err}");
                            backend.stop();
                            return;
                        }
                    }
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(4)),
                Err(err) => {
                    println!("  ! 抓帧错误：{err}");
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        }

        let Some((width, height, first_bytes)) = first else {
            println!("✗ 5 秒内没拿到可读回的帧");
            backend.stop();
            return;
        };

        // ⑤ 启动编码管道
        let out = std::env::temp_dir().join("gm-capture-test.mp4");
        let _ = std::fs::remove_file(&out);
        let fps = 30u32;

        let pipeline_config = PipelineConfig {
            width,
            height,
            fps,
            bitrate: 6_000_000,
            gop_seconds: 2,
            output: out.clone(),
            encoder: caps.selected.h264_name().to_owned(),
            hardware: caps.using_hardware(),
        };

        println!("\n启动编码管道：{}×{} @ {}fps → {}", width, height, fps, out.display());
        println!("  编码器：{}", pipeline_config.encoder);
        println!("  每帧 {} KB，每秒约 {:.1} MB", 
            pipeline_config.frame_bytes() / 1024,
            pipeline_config.bytes_per_second() as f64 / 1_048_576.0);

        let mut pipeline = EncoderPipeline::new(pipeline_config.clone());
        if let Err(err) = pipeline.start(&ffmpeg.path) {
            println!("✗ 管道启动失败：{err}");
            backend.stop();
            return;
        }

        // ⑥ 写入首帧 + 持续录制
        if let Err(err) = pipeline.write_frame(&first_bytes) {
            println!("✗ 写首帧失败：{err}");
            pipeline.abort();
            backend.stop();
            return;
        }

        let seconds = std::env::var("GM_CAPTURE_SECONDS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(3u64);
        println!("\n录制 {seconds} 秒…");

        let record_deadline = Instant::now() + Duration::from_secs(seconds);
        let frame_interval = Duration::from_millis(1000 / u64::from(fps));
        let mut next_frame_at = Instant::now();
        let mut written = 1u64;
        let mut captured = 0u64;

        while Instant::now() < record_deadline {
            // 按帧率节流：WGC 的帧到达频率与目标帧率不一定一致
            if Instant::now() < next_frame_at {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }

            match backend.try_acquire_frame() {
                Ok(Some(frame)) => {
                    captured += 1;
                    // 尺寸变化时跳过（需要重建管道，这里简单跳过并计数）
                    if frame.width != width || frame.height != height {
                        continue;
                    }
                    match backend.read_frame_to_cpu(&mut reader, &frame) {
                        Ok(pixels) => {
                            if let Err(err) = pipeline.write_frame(&pixels.bytes) {
                                println!("✗ 写入失败：{err}");
                                break;
                            }
                            written += 1;
                            next_frame_at += frame_interval;
                        }
                        Err(err) => {
                            println!("  ! 读回失败：{err}");
                        }
                    }
                }
                Ok(None) => {
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(_) => {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }

        println!("  采集 {captured} 帧，写入 {written} 帧");
        println!("  读回统计：{} 帧 / {:.1} MB",
            reader.frames_read(),
            reader.bytes_read() as f64 / 1_048_576.0);

        // ⑦ 收尾
        println!("\n收尾（关闭 stdin，等 ffmpeg 写完 moov）…");
        let finish_started = Instant::now();
        match pipeline.finish() {
            Ok(code) => println!("✓ 管道正常结束（退出码 {code}，耗时 {:?}）", finish_started.elapsed()),
            Err(err) => println!("✗ 收尾失败：{err}"),
        }

        backend.stop();
        println!("✓ 捕获已停止");

        // ⑧ 验证产物
        if !out.is_file() {
            println!("\n✗ 输出文件不存在");
            return;
        }
        let size = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
        println!("\n输出：{}", out.display());
        println!("大小：{} 字节（{:.2} MB）", size, size as f64 / 1_048_576.0);

        // ffprobe 检查
        if let Some(probe_bin) = ffmpeg.path.parent().map(|p| p.join("ffprobe.exe")) {
            if probe_bin.is_file() {
                let output = std::process::Command::new(&probe_bin)
                    .args([
                        "-v", "error",
                        "-show_entries", "format=duration,size",
                        "-show_entries", "stream=codec_name,width,height,nb_frames,pix_fmt",
                        "-of", "default=noprint_wrappers=1",
                    ])
                    .arg(&out)
                    .output();
                if let Ok(output) = output {
                    println!("\nffprobe：");
                    for line in String::from_utf8_lossy(&output.stdout).lines() {
                        println!("  {}", line.trim());
                    }
                }
            }
        }

        // ⑨ 判定
        if size > 10_000 {
            println!("\n✓✓ 成功录出带画面的 MP4（{size} 字节）");
            println!("   文件保留在：{}", out.display());
        } else {
            println!("\n✗ 文件过小（{size} 字节），可能没有正确编码");
        }
    }
}

fn main() {
    #[cfg(all(windows, feature = "wgc"))]
    real::run();

    #[cfg(not(all(windows, feature = "wgc")))]
    println!("需要 Windows 且启用 wgc：\n  cargo run --example capture_to_mp4 --features wgc");
}
