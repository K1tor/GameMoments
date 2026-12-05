//! 编码器探测真机验证：用仓库自带的 ffmpeg 跑完整探测流程。
//!
//! 用法（需先确保仓库里有 tools/ffmpeg/ffmpeg.exe）：
//! ```text
//! cargo run --example encoder_probe --features wgc
//! ```

use gm_capture::encoder::{EncoderKind, EncoderProbe};

fn main() {
    // 仓库自带 ffmpeg 的常见相对路径（从 engine/ 目录运行时）
    let candidates = [
        "../tools/ffmpeg/ffmpeg.exe",
        "../dist/GameMoments-0.2.0-win-x64/ffmpeg/ffmpeg.exe",
        "ffmpeg",
    ];

    let mut chosen = None;
    for path in candidates {
        let probe = EncoderProbe::with_ffmpeg(path);
        if probe.ffmpeg_available() {
            println!("✓ 找到 ffmpeg：{path}\n");
            chosen = Some(probe);
            break;
        }
    }

    let Some(probe) = chosen else {
        println!("✗ 没找到可用的 ffmpeg");
        println!("  请从仓库根目录运行，或把 ffmpeg 放进 PATH。");
        return;
    };

    println!("=== 完整探测（含真实编码验证）===\n");
    match probe.probe() {
        Ok(caps) => {
            println!("{}", caps.summary());
            println!("  选中：{}", caps.selected.label());
            println!("  是否硬件：{}", if caps.using_hardware() { "是" } else { "否" });

            println!("\n  发现的编码器：");
            for kind in &caps.available {
                println!("    · {}", kind.label());
            }

            println!("\n  验证通过的编码器：");
            for kind in &caps.verified {
                println!("    · {}", kind.label());
            }

            println!("\n  探测说明：");
            for note in &caps.notes {
                println!("    · {note}");
            }

            // 生成真实参数，供人工核对
            println!("\n=== 选中编码器的 ffmpeg 参数（1080p60 / 20Mbps / GoP 2s）===");
            let args = EncoderProbe::encoder_args(caps.selected, 20_000_000, 2, 60);
            println!("  {}", args.join(" "));

            // 对比各编码器的参数差异
            println!("\n=== 各编码器参数差异 ===");
            for kind in [
                EncoderKind::Nvenc,
                EncoderKind::Amf,
                EncoderKind::Qsv,
                EncoderKind::Software,
            ] {
                let args = EncoderProbe::encoder_args(kind, 20_000_000, 2, 60).join(" ");
                println!("  {:<16} {}", kind.label(), args);
            }
        }
        Err(err) => println!("✗ 探测失败：{err}"),
    }
}
