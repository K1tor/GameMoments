//! 编码管道真机验证：合成 BGRA 帧 → ffmpeg stdin → MP4 → ffprobe 校验。
//!
//! # 为什么用合成帧而不是真实捕获
//!
//! WGC 在沙箱/服务会话里会被系统拒绝（`E_ACCESSDENIED`），
//! 但那属于**权限环境**问题，与编码链路本身无关。为了把「管道是否真的能出片」
//! 这件事独立验证清楚，这里直接构造已知内容的 BGRA 帧。
//!
//! 这验证的是：帧格式、行距、stdin 写入、ffmpeg 参数、收尾顺序、产物完整性。
//! **唯独不验证**的是「WGC 纹理读回的字节是否与屏幕一致」——那部分需要真实桌面。
//!
//! 用法：
//! ```text
//! cargo run -p gm-engine --example pipeline_smoke
//! ```

use std::time::Instant;

use gm_engine::locate_ffmpeg;
use gm_engine::pipeline::{EncoderPipeline, PipelineConfig};
use gm_capture::EncoderProbe;

/// 生成一帧 BGRA 测试图：渐变 + 移动色块（便于肉眼确认画面在动）。
fn make_frame(width: u32, height: u32, frame_index: u32) -> Vec<u8> {
    let mut bytes = vec![0u8; (width * height * 4) as usize];
    let block_size = 80u32;
    // 色块每帧右移 4 像素
    let block_x = (frame_index * 4) % width.saturating_sub(block_size);
    let block_y = height / 2 - block_size / 2;

    for y in 0..height {
        for x in 0..width {
            let offset = ((y * width + x) * 4) as usize;

            let in_block = x >= block_x
                && x < block_x + block_size
                && y >= block_y
                && y < block_y + block_size;

            let (b, g, r) = if in_block {
                // 色块：橙色
                (0u8, 165u8, 255u8)
            } else {
                // 背景：水平渐变（BGR 顺序）
                let ratio = (x as f32 / width as f32 * 255.0) as u8;
                (ratio, ratio / 2, 255 - ratio)
            };

            bytes[offset] = b;
            bytes[offset + 1] = g;
            bytes[offset + 2] = r;
            bytes[offset + 3] = 255; // alpha
        }
    }
    bytes
}

fn main() {
    println!("=== 编码管道真机验证（合成帧）===\n");

    let Some(ffmpeg) = locate_ffmpeg(None) else {
        println!("✗ 没找到 ffmpeg");
        return;
    };
    println!("✓ ffmpeg：{}", ffmpeg.path.display());

    // 编码器选型
    let probe = EncoderProbe::with_ffmpeg(&ffmpeg.path);
    let caps = match probe.probe() {
        Ok(c) => c,
        Err(e) => {
            println!("✗ 编码器探测失败：{e}");
            return;
        }
    };
    println!("✓ 编码器：{}（硬件：{}）", caps.selected.label(), caps.using_hardware());
    println!("  验证通过：{} 个 / 发现 {} 个", caps.verified.len(), caps.available.len());

    // 与真实捕获一致的分辨率
    let width = 1280u32;
    let height = 720u32;
    let fps = 30u32;
    let seconds = 3u64;
    let total_frames = fps as u64 * seconds;

    let out = std::env::temp_dir().join("gm-pipeline-smoke.mp4");
    let _ = std::fs::remove_file(&out);

    let config = PipelineConfig {
        width,
        height,
        fps,
        bitrate: 6_000_000,
        gop_seconds: 2,
        output: out.clone(),
        encoder: caps.selected.h264_name().to_owned(),
        hardware: caps.using_hardware(),
    };

    println!("\n配置：{width}×{height} @ {fps}fps，{seconds} 秒（{total_frames} 帧）");
    println!("  每帧 {} KB，每秒 {:.1} MB",
        config.frame_bytes() / 1024,
        config.bytes_per_second() as f64 / 1_048_576.0);
    println!("  输出：{}", out.display());

    // 启动管道
    let mut pipeline = EncoderPipeline::new(config.clone());
    let start = Instant::now();
    if let Err(err) = pipeline.start(&ffmpeg.path) {
        println!("✗ 启动失败：{err}");
        return;
    }
    println!("✓ 管道已启动（{:?}）", start.elapsed());

    // 写入帧
    println!("\n写入 {total_frames} 帧…");
    let write_start = Instant::now();
    for index in 0..total_frames {
        let frame = make_frame(width, height, index as u32);
        if let Err(err) = pipeline.write_frame(&frame) {
            println!("✗ 第 {index} 帧写入失败：{err}");
            pipeline.abort();
            return;
        }
    }
    let write_elapsed = write_start.elapsed();
    println!(
        "✓ 已写入 {} 帧 / {:.1} MB（耗时 {:?}，约 {:.0} fps）",
        pipeline.frames_written(),
        pipeline.bytes_written() as f64 / 1_048_576.0,
        write_elapsed,
        total_frames as f64 / write_elapsed.as_secs_f64()
    );

    // 收尾
    println!("\n收尾…");
    let finish_start = Instant::now();
    match pipeline.finish() {
        Ok(code) => println!("✓ 管道正常结束（退出码 {code}，耗时 {:?}）", finish_start.elapsed()),
        Err(err) => {
            println!("✗ 收尾失败：{err}");
            return;
        }
    }

    // 验证产物
    if !out.is_file() {
        println!("\n✗ 输出文件不存在");
        return;
    }
    let size = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
    println!("\n输出：{}（{:.2} MB）", out.display(), size as f64 / 1_048_576.0);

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
                let text = String::from_utf8_lossy(&output.stdout);
                for line in text.lines() {
                    println!("  {}", line.trim());
                }

                // 断言关键指标
                let has_codec = text.contains("codec_name=h264");
                let has_size = text.contains(&format!("width={width}"))
                    && text.contains(&format!("height={height}"));
                println!("\n判定：");
                println!("  {} 编码为 H.264", if has_codec { "✓" } else { "✗" });
                println!("  {} 分辨率 {width}×{height}", if has_size { "✓" } else { "✗" });
                println!("  {} 文件大小 {} 字节", if size > 20_000 { "✓" } else { "✗" }, size);
            }
        }
    }

    println!("\n文件保留在：{}", out.display());
    println!("可手动播放确认画面（应是渐变背景 + 左右移动的橙色方块）");
    println!("\n=== 验证结束 ===");
}
