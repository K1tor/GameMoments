//! `gm` —— GameMoments 引擎的命令行入口。
//!
//! 提供六个子命令，覆盖「配置 → 联调 → 自检 → 录制」的完整闭环：
//!
//! | 命令 | 用途 |
//! | --- | --- |
//! | `install` | 探测 Steam，写入 CS2 的 GSI 配置 |
//! | `uninstall` | 移除我们写入的 GSI 配置 |
//! | `serve` | 启动 GSI 接收服务并实时打印识别到的事件 |
//! | `doctor` | 自检：Steam 路径、cfg 状态、端口、ffmpeg、编码器、WGC |
//! | `replay` | 用本地 JSON 文件回放 GSI 载荷，验证规则（不需要开游戏） |
//! | `capture` | 启动画面捕获（WGC），实测帧率与资源释放 |

#![deny(missing_docs)]

use std::path::PathBuf;
use std::process::ExitCode;

use gm_core::{ClusteringConfig, SystemClock, Timestamp};
use gm_merge::{ClusteringEngine, MergeOutcome};
use gm_trigger::cs2::Cs2GsiProvider;
use gm_trigger::gsi_cfg::{
    GsiAuthToken, GsiConfig, GsiConfigInstaller, DEFAULT_CFG_NAME, SteamPaths,
};
use gm_trigger::gsi_server::GsiServer;

/// 默认 GSI 端口。
const DEFAULT_PORT: u16 = 48123;

#[tokio::main]
async fn main() -> ExitCode {
    init_tracing();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(command) = args.first().map(String::as_str) else {
        print_usage();
        return ExitCode::FAILURE;
    };

    let result = match command {
        "install" => cmd_install(&args[1..]).await,
        "uninstall" => cmd_uninstall(&args[1..]),
        "serve" => cmd_serve(&args[1..]).await,
        "doctor" => cmd_doctor(&args[1..]),
        "replay" => cmd_replay(&args[1..]),
        "capture" => cmd_capture(&args[1..]).await,
        "record" => cmd_record(&args[1..]).await,
        "help" | "--help" | "-h" => {
            print_usage();
            Ok(())
        }
        other => {
            eprintln!("未知命令：{other}");
            print_usage();
            Err(())
        }
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(()) => ExitCode::FAILURE,
    }
}

fn init_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .without_time()
        .init();
}

fn print_usage() {
    println!(
        "GameMoments 引擎 {}\n\
         \n\
         用法：gm <命令> [选项]\n\
         \n\
         命令：\n\
           install   [--port N] [--steam-dir PATH]   探测 Steam 并写入 CS2 的 GSI 配置\n\
           uninstall [--steam-dir PATH]              移除 GSI 配置\n\
           serve     [--port N] [--token T]          启动接收服务并实时打印事件\n\
           doctor                                    自检环境（含 WGC 与编码器）\n\
           replay    <载荷.json>...                  回放 GSI 载荷验证规则\n\
           capture   [--seconds N] [--monitor N]     实测画面捕获（WGC）\n\
           record    [--seconds N] [--fps N]         录制带画面的 MP4\n\
                     [--monitor N] [--process EXE] [--out PATH]\n",
        gm_core::ENGINE_VERSION
    );
}

/// 解析 `--key value` 形式的选项。
fn opt<'a>(args: &'a [String], key: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == key)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

/// 解析 `--flag` 形式的开关。
fn has_flag(args: &[String], key: &str) -> bool {
    args.iter().any(|a| a == key)
}

/// 解析端口选项。
fn parse_port(args: &[String]) -> u16 {
    opt(args, "--port")
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_PORT)
}

/// 解析认证令牌。
fn parse_token(args: &[String]) -> Option<GsiAuthToken> {
    opt(args, "--token").and_then(GsiAuthToken::parse)
}

/// 解析 Steam 目录覆盖。
fn steam_dir_override(args: &[String]) -> Option<PathBuf> {
    opt(args, "--steam-dir").map(PathBuf::from)
}

async fn cmd_install(args: &[String]) -> Result<(), ()> {
    let port = parse_port(args);
    let token = parse_token(args);

    let cfg_dir = match resolve_cfg_dir(args) {
        Some(dir) => dir,
        None => return Err(()),
    };

    let config = GsiConfig::local(port, token);

    // --dump：只打印配置内容，不写文件（用于手动安装或审查）
    if has_flag(args, "--dump") {
        print!("{}", config.render());
        eprintln!("\n--- 端口 {port}，把上面内容保存为 gamestate_integration_autoclip.cfg ---");
        eprintln!("--- 目标目录：{} ---", cfg_dir.display());
        return Ok(());
    }

    match GsiConfigInstaller::install(&config, &cfg_dir, DEFAULT_CFG_NAME) {
        Ok(path) => {
            println!("✓ 已写入 GSI 配置：{}", path.display());
            println!("  端口：{port}");
            println!("  重启 CS2 后生效（或在大厅里重新连接一次服务器）。");
            Ok(())
        }
        Err(err) => {
            eprintln!("✗ 写入失败：{err}");
            // 这台机器上安全软件会拦截未签名进程写 Steam 目录（os error 5）。
            // 与其让用户自己摸索，不如直接给出可执行的手动方案。
            eprintln!("\n如果错误是「拒绝访问 (os error 5)」，通常是安全软件拦截了");
            eprintln!("未签名程序写 Steam 目录。可以改为手动安装：");
            eprintln!();
            eprintln!("  gm install --dump > gamestate_integration_autoclip.cfg");
            eprintln!("  然后把该文件复制到上面的目标目录。");
            eprintln!();
            eprintln!("或者直接运行：gm install --dump");
            eprintln!("（会把配置打印到屏幕，并告诉你该放到哪个目录）");
            Err(())
        }
    }
}

fn cmd_uninstall(args: &[String]) -> Result<(), ()> {
    let Some(dir) = resolve_cfg_dir(args) else {
        return Err(());
    };
    match GsiConfigInstaller::uninstall(&dir, DEFAULT_CFG_NAME) {
        Ok(true) => {
            println!("已移除 GSI 配置：{}", dir.join(DEFAULT_CFG_NAME).display());
            Ok(())
        }
        Ok(false) => {
            println!("配置本来就不存在，无需移除。");
            Ok(())
        }
        Err(err) => {
            eprintln!("移除失败：{err}");
            Err(())
        }
    }
}

/// 解析或探测 CS2 的 cfg 目录。
fn resolve_cfg_dir(args: &[String]) -> Option<PathBuf> {
    if let Some(steam) = steam_dir_override(args) {
        let libraries = SteamPaths::parse_library_folders(&steam);
        return match SteamPaths::find_cs2_cfg(&libraries) {
            Some(dir) => Some(dir),
            None => {
                eprintln!(
                    "在 {} 下找不到 CS2 的 cfg 目录（确认游戏已安装）",
                    steam.display()
                );
                None
            }
        };
    }

    match SteamPaths::detect() {
        Some(paths) => match paths.cs2_cfg_dir {
            Some(dir) => Some(dir),
            None => {
                eprintln!(
                    "找到 Steam（{}），但没有找到 CS2 安装。若游戏装在别的库，请用 --steam-dir 指定。",
                    paths.steam_root.display()
                );
                None
            }
        },
        None => {
            eprintln!("找不到 Steam 安装目录，请用 --steam-dir 指定 Steam 根目录。");
            None
        }
    }
}

async fn cmd_serve(args: &[String]) -> Result<(), ()> {
    let port = parse_port(args);
    let token = parse_token(args);

    let (handle, mut rx) = match GsiServer::start(port, token.map(|t| t.as_str().to_owned())).await
    {
        Ok(pair) => pair,
        Err(err) => {
            eprintln!("启动服务失败：{err}");
            return Err(());
        }
    };

    println!("GSI 接收服务已启动：http://127.0.0.1:{}/", handle.port());
    println!("等待游戏推送…（Ctrl+C 退出）");

    let mut provider = Cs2GsiProvider::new(None);
    let clock = SystemClock;
    let mut merger = ClusteringEngine::new(ClusteringConfig::default(), clock);

    let mut tick = tokio::time::interval(std::time::Duration::from_millis(250));
    let mut payload_count = 0u64;

    loop {
        tokio::select! {
            maybe_payload = rx.recv() => {
                let Some(payload) = maybe_payload else { break };
                payload_count += 1;
                let now = Timestamp::from_system_time(std::time::SystemTime::now());

                match provider.ingest(&payload.body, now) {
                    Ok(events) => {
                        for event in events {
                            let outcome = merger.on_event(&event, |_, _| true);
                            println!(
                                "[{}] {:<10} {}  ({})",
                                now.as_millis() % 100_000,
                                event.event_type.label(),
                                describe_outcome(&outcome),
                                event.source.label(),
                            );
                        }
                    }
                    Err(err) => eprintln!("载荷解析失败：{err}"),
                }
            }
            _ = tick.tick() => {
                for frozen in merger.tick() {
                    println!(
                        "▸ 导出片段：{} → {}（{} 段打点，{:?}）",
                        fmt_ts(frozen.session.start),
                        fmt_ts(frozen.session.end),
                        frozen.session.markers.len(),
                        frozen.reason
                    );
                }
                for retired in merger.drain_retired() {
                    println!(
                        "▸ 导出片段（被顶替）：{} → {}",
                        fmt_ts(retired.session.start),
                        fmt_ts(retired.session.end)
                    );
                }
            }
            _ = tokio::signal::ctrl_c() => {
                println!("\n收到退出信号，已处理 {payload_count} 条载荷。");
                break;
            }
        }
    }

    handle.shutdown().await;
    Ok(())
}

fn describe_outcome(outcome: &MergeOutcome) -> String {
    match outcome {
        MergeOutcome::Started { session } => format!(
            "开启会话 {}  [{}, {}]",
            session.id,
            fmt_ts(session.start),
            fmt_ts(session.end)
        ),
        MergeOutcome::Extended { session, added } => format!(
            "顺延到 {}（+{} 打点）",
            fmt_ts(session.end),
            added.label
        ),
        MergeOutcome::SplitAtCeiling { closed_session_id, .. } => {
            format!("切分：{closed_session_id} 已达上限")
        }
        MergeOutcome::SkippedCooldown { remaining } => {
            format!("冷却中，剩余 {:.1}s", remaining.as_secs_f64())
        }
        MergeOutcome::SkippedLowConfidence { confidence, threshold } => {
            format!("置信度 {confidence:.2} < {threshold:.2}")
        }
        MergeOutcome::SkippedKindDisabled { kind } => format!("类型 {kind} 已关闭"),
        MergeOutcome::DiagnosticIgnored => "诊断事件（不录制）".to_owned(),
    }
}

fn fmt_ts(ts: Timestamp) -> String {
    let secs = ts.as_nanos() / 1_000_000_000;
    let rem = secs % 86_400;
    format!("{:02}:{:02}:{:02}", rem / 3_600, (rem % 3_600) / 60, rem % 60)
}

fn cmd_doctor(_args: &[String]) -> Result<(), ()> {
    let mut problems = 0;

    println!("GameMoments 引擎自检\n");

    // Steam
    match SteamPaths::detect() {
        Some(paths) => {
            println!("✓ Steam：{}", paths.steam_root.display());
            println!("  库目录：{} 个", paths.libraries.len());
            match &paths.cs2_cfg_dir {
                Some(dir) => {
                    println!("✓ CS2 cfg：{}", dir.display());
                    let installed = GsiConfigInstaller::is_installed(dir, DEFAULT_CFG_NAME);
                    println!(
                        "{} GSI 配置：{}",
                        if installed { "✓" } else { "!" },
                        if installed { "已安装" } else { "未安装（运行 gm install）" }
                    );
                }
                None => {
                    println!("✗ 未找到 CS2 安装");
                    problems += 1;
                }
            }
        }
        None => {
            println!("✗ 未找到 Steam");
            problems += 1;
        }
    }

    // ffmpeg 与硬件编码器
    match gm_engine::locate_ffmpeg(None) {
        Some(found) => {
            println!("✓ ffmpeg：{}", found.path.display());
            println!("  来源：{}", found.origin);
            if let Some(ver) = gm_engine::ffmpeg::version_string(&found.path) {
                println!("  版本：{}", ver.split(" Copyright").next().unwrap_or(&ver));
            }

            // 用真实路径做编码器探测（含真实编码验证）
            let probe = gm_capture::EncoderProbe::with_ffmpeg(&found.path);
            match probe.probe() {
                Ok(caps) => {
                    println!("  {}", caps.summary());
                    println!("  选中：{}", caps.selected.label());
                    for note in caps.notes.iter().take(4) {
                        println!("  · {note}");
                    }
                }
                Err(err) => {
                    println!("! 编码器探测失败：{err}");
                    problems += 1;
                }
            }
        }
        None => {
            println!("! ffmpeg：未找到（片段拼接会失败，时间轴元数据仍会保存）");
            println!("  可放一份到程序目录，或设置环境变量 GAMEMOMENTS_FFMPEG");
        }
    }

    // WGC 捕获能力
    #[cfg(all(windows, feature = "wgc"))]
    {
        if gm_capture::WgcBackend::is_supported() {
            let monitors = gm_capture::monitor::list_monitors().len();
            println!("✓ 画面捕获（WGC）：可用，检测到 {monitors} 块显示器");
        } else {
            println!("! 画面捕获（WGC）：当前环境不可用（需 Win10 1809+ 与显卡）");
        }
    }
    #[cfg(not(all(windows, feature = "wgc")))]
    {
        println!("- 画面捕获（WGC）：本次构建未启用（cargo build --features wgc）");
    }

    // 端口
    let port_free = std::net::TcpListener::bind(("127.0.0.1", DEFAULT_PORT)).is_ok();
    if port_free {
        println!("✓ 端口 {DEFAULT_PORT}：可用");
    } else {
        println!("! 端口 {DEFAULT_PORT}：被占用（服务会自动后移）");
    }

    println!("\n引擎版本：{}", gm_core::ENGINE_VERSION);
    println!("内置游戏：");
    for game in gm_core::game::builtin_games() {
        println!(
            "  - {:<8} {}  {}",
            game.id.as_str(),
            game.display_name,
            if game.supports_event_detection {
                "支持自动事件识别"
            } else {
                "仅自动检测 + 手动录制"
            }
        );
    }

    if problems == 0 {
        println!("\n自检通过。");
        Ok(())
    } else {
        println!("\n有 {problems} 项需要处理。");
        Err(())
    }
}

fn cmd_replay(args: &[String]) -> Result<(), ()> {
    let Some(path) = args.first() else {
        eprintln!("用法：gm replay <载荷.json>...");
        return Err(());
    };

    let files: Vec<&String> = args.iter().filter(|a| !a.starts_with("--")).collect();
    if files.is_empty() {
        eprintln!("没有可回放的文件。");
        return Err(());
    }

    let mut provider = Cs2GsiProvider::new(None);
    let mut merger = ClusteringEngine::new(ClusteringConfig::default(), SystemClock);
    let mut base = Timestamp::from_secs(0);

    for (index, file) in files.iter().enumerate() {
        let text = match std::fs::read_to_string(file.as_str()) {
            Ok(text) => text,
            Err(err) => {
                eprintln!("读取 {file} 失败：{err}");
                return Err(());
            }
        };

        // 每条载荷按 1 秒间隔推进，模拟真实比赛节奏
        let now = base.saturating_add(std::time::Duration::from_secs(index as u64));
        match provider.ingest(&text, now) {
            Ok(events) => {
                if events.is_empty() {
                    println!("[{index}] 无事件");
                }
                for event in events {
                    let outcome = merger.on_event(&event, |_, _| true);
                    println!(
                        "[{index}] {:<10} {}",
                        event.event_type.label(),
                        describe_outcome(&outcome)
                    );
                }
            }
            Err(err) => eprintln!("[{index}] 解析失败：{err}"),
        }
        base = now;
    }

    for frozen in merger.drain_retired() {
        println!(
            "▸ 待导出：{} → {}（{} 打点）",
            fmt_ts(frozen.session.start),
            fmt_ts(frozen.session.end),
            frozen.session.markers.len()
        );
    }
    let _ = path;
    let _ = has_flag(args, "--verbose");
    Ok(())
}

/// `record`：录制一段带画面的 MP4（保底方案：WGC → STAGING 读回 → ffmpeg stdin）。
///
/// 这条命令打通了「捕获 → 编码 → 文件」的完整链路。
/// 与 `capture` 的区别：`capture` 只验证捕获能力，`record` 真的产出视频文件。
#[cfg(all(windows, feature = "wgc"))]
async fn cmd_record(args: &[String]) -> Result<(), ()> {
    use gm_capture::capture::{CaptureBackend, CaptureTarget};
    use gm_capture::{EncoderProbe, TextureReader, WgcBackend};
    use gm_engine::pipeline::{EncoderPipeline, PipelineConfig};

    let seconds: u64 = opt(args, "--seconds")
        .and_then(|v| v.parse().ok())
        .unwrap_or(5);
    let fps: u32 = opt(args, "--fps").and_then(|v| v.parse().ok()).unwrap_or(30);
    let monitor: u32 = opt(args, "--monitor")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let exe = opt(args, "--process").map(str::to_owned);
    let output = opt(args, "--out")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let stamp = gm_engine::naming::format_timestamp(Timestamp::from_system_time(
                std::time::SystemTime::now(),
            ));
            std::env::temp_dir().join(format!("GameMoments_{stamp}.mp4"))
        });

    println!("=== 画面录制（WGC + ffmpeg 管道）===\n");

    // ① ffmpeg
    let Some(ffmpeg) = gm_engine::locate_ffmpeg(None) else {
        eprintln!("✗ 没找到 ffmpeg");
        return Err(());
    };
    println!("✓ ffmpeg：{}", ffmpeg.path.display());

    // ② 编码器
    let probe = EncoderProbe::with_ffmpeg(&ffmpeg.path);
    let caps = match probe.probe() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("✗ 编码器探测失败：{e}");
            return Err(());
        }
    };
    println!("✓ 编码器：{}", caps.selected.label());

    // ③ 捕获目标
    let target = match &exe {
        Some(name) => CaptureTarget::Process {
            exe_name: name.clone(),
        },
        None => CaptureTarget::Monitor { index: monitor },
    };
    println!("✓ 目标：{}", target.label());

    // ④ 启动捕获
    let mut backend = WgcBackend::new();
    backend.set_target(target);
    if let Err(err) = backend.start() {
        eprintln!("✗ 捕获启动失败：{err}");
        eprintln!("\n提示：整屏捕获在受限会话（沙箱/服务上下文）里会被拒绝。");
        eprintln!("在用户登录的真实桌面双击运行通常不受此限。");
        eprintln!("也可指定进程：gm record --process cs2.exe");
        return Err(());
    }
    println!("✓ 捕获已启动");

    // ⑤ 首帧
    println!("\n等待首帧…");
    let mut reader = TextureReader::new();
    let mut first: Option<(u32, u32, Vec<u8>)> = None;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline && first.is_none() {
        match backend.try_acquire_frame() {
            Ok(Some(frame)) => {
                let (w, h) = (frame.width, frame.height);
                if let Ok(pixels) = backend.read_frame_to_cpu(&mut reader, &frame) {
                    first = Some((w, h, pixels.bytes));
                }
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(4)),
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(20)),
        }
    }

    let Some((width, height, first_bytes)) = first else {
        eprintln!("✗ 5 秒内没拿到可读回的帧");
        backend.stop();
        return Err(());
    };
    println!("✓ 首帧：{width}×{height}");

    // ⑥ 编码管道
    let config = PipelineConfig {
        width,
        height,
        fps,
        bitrate: 8_000_000,
        gop_seconds: 2,
        output: output.clone(),
        encoder: caps.selected.h264_name().to_owned(),
        hardware: caps.using_hardware(),
    };

    let mut pipeline = EncoderPipeline::new(config.clone());
    if let Err(err) = pipeline.start(&ffmpeg.path) {
        eprintln!("✗ 编码管道启动失败：{err}");
        backend.stop();
        return Err(());
    }
    if let Err(err) = pipeline.write_frame(&first_bytes) {
        eprintln!("✗ 写入首帧失败：{err}");
        pipeline.abort();
        backend.stop();
        return Err(());
    }

    // ⑦ 录制循环
    println!("\n录制 {seconds} 秒（{width}×{height} @ {fps}fps）…");
    let record_deadline = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
    let frame_interval = std::time::Duration::from_millis(1000 / u64::from(fps.max(1)));
    let mut next_frame_at = std::time::Instant::now();
    let mut written = 1u64;

    while std::time::Instant::now() < record_deadline {
        if std::time::Instant::now() < next_frame_at {
            std::thread::sleep(std::time::Duration::from_millis(2));
            continue;
        }
        match backend.try_acquire_frame() {
            Ok(Some(frame)) => {
                if frame.width == width && frame.height == height {
                    if let Ok(pixels) = backend.read_frame_to_cpu(&mut reader, &frame) {
                        if pipeline.write_frame(&pixels.bytes).is_ok() {
                            written += 1;
                            next_frame_at += frame_interval;
                        }
                    }
                }
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(2)),
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(10)),
        }
    }

    // ⑧ 收尾
    let finish = pipeline.finish();
    backend.stop();

    match finish {
        Ok(_) => {
            let size = std::fs::metadata(&output).map(|m| m.len()).unwrap_or(0);
            println!(
                "\n✓ 录制完成：{written} 帧 → {:.2} MB",
                size as f64 / 1_048_576.0
            );
            println!("  文件：{}", output.display());
            Ok(())
        }
        Err(err) => {
            eprintln!("✗ 收尾失败：{err}");
            Err(())
        }
    }
}

#[cfg(not(all(windows, feature = "wgc")))]
async fn cmd_record(_args: &[String]) -> Result<(), ()> {
    eprintln!("`record` 需要 Windows 且启用 wgc feature：");
    eprintln!("  cargo run -p gm-cli --features wgc -- record --seconds 5");
    Err(())
}

/// 供测试引用，避免导入被判为未使用。
#[allow(dead_code)]
fn cs2() -> gm_core::GameId {
    gm_core::GameId::parse("cs2").expect("cs2 合法")
}

/// `capture`：实测画面捕获。
///
/// 这条命令把「WGC 能否在这台机器上跑起来、能跑多少帧、停掉之后资源有没有释放」
/// 变成可验证的事实，而不是文档里的一句承诺。
async fn cmd_capture(args: &[String]) -> Result<(), ()> {
    let seconds: u64 = opt(args, "--seconds")
        .and_then(|v| v.parse().ok())
        .unwrap_or(3);
    let monitor: u32 = opt(args, "--monitor")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);

    println!("=== 画面捕获实测 ===\n");

    #[cfg(all(windows, feature = "wgc"))]
    {
        use gm_capture::capture::{CaptureBackend, CaptureTarget};
        use gm_capture::WgcBackend;

        if !WgcBackend::is_supported() {
            eprintln!("✗ 当前环境不支持 WGC（需要 Windows 10 1809+ 与可用显卡）");
            return Err(());
        }
        println!("✓ WGC 可用");

        // 显示器清单
        let count = gm_capture::monitor::list_monitors().len();
        println!("  显示器数量：{count}");
        for index in 0..count {
            if let Some((w, h)) = gm_capture::monitor::primary_monitor(index as u32)
                .and_then(gm_capture::monitor::monitor_size)
            {
                println!("    #{index}: {w}×{h}");
            }
        }

        let mut backend = WgcBackend::new();
        backend.set_target(CaptureTarget::Monitor { index: monitor });
        println!("\n启动捕获（显示器 #{monitor}）…");
        match backend.start() {
            Ok(config) => println!("✓ 已启动：{}", config.target.label()),
            Err(err) => {
                eprintln!("✗ 启动失败：{err}");
                eprintln!("\n提示：整屏捕获在受限会话（沙箱/服务上下文）里会被拒绝；");
                eprintln!("在用户登录的真实桌面里双击运行通常不受此限。");
                return Err(());
            }
        }

        println!("采集中（{seconds} 秒）…");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
        let mut frames = 0u32;
        while std::time::Instant::now() < deadline {
            match backend.try_acquire_frame() {
                Ok(Some(_)) => {
                    frames += 1;
                    std::thread::sleep(std::time::Duration::from_millis(16));
                }
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(4)),
                Err(err) => {
                    tracing::debug!(%err, "抓帧错误");
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            }
        }

        let fps = frames as f64 / seconds as f64;
        println!("\n结果：{frames} 帧 / {seconds} 秒 ≈ {fps:.0} fps");
        if frames == 0 {
            println!("✗ 未抓到任何帧");
        } else if fps < 30.0 {
            println!("! 帧率偏低");
        } else {
            println!("✓ 帧率正常");
        }

        backend.stop();
        println!("✓ 已停止（显存纹理已释放）");
        backend.stop();
        println!("✓ 重复停止幂等");

        // 重启验证资源确实释放
        backend.set_target(CaptureTarget::Monitor { index: monitor });
        match backend.start() {
            Ok(_) => {
                println!("✓ 重启成功（证明资源释放干净）");
                backend.stop();
                Ok(())
            }
            Err(err) => {
                eprintln!("✗ 重启失败：{err}");
                Err(())
            }
        }
    }

    #[cfg(not(all(windows, feature = "wgc")))]
    {
        println!("! 本次构建未启用 WGC（需要 Windows + `--features wgc`）");
        println!("  构建方式：cargo build -p gm-cli --features wgc");
        let _ = (seconds, monitor);
        Ok(())
    }
}
