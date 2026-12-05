# GameMoments 引擎（Rust）

GameMoments 的下一代核心：把「游戏感知」与「录制」彻底切开，让新增游戏不再需要动录制链路。

> 完整的架构说明与设计决策见 [../docs/architecture.md](../docs/architecture.md)。

## 构建

```bash
cd engine

# 基础构建（不含 Windows 专用捕获后端，可在任何平台跑环形缓冲与合并逻辑的测试）
cargo build --workspace

# 带画面捕获（Windows + Windows SDK）
cargo build --workspace --features gm-capture/wgc
cargo build -p gm-cli --features wgc
```

`wgc` 是**可选特性**：默认构建不拉入 `windows` crate，
因此环形缓冲、事件合并、GSI 解析这些核心逻辑可以在无显卡环境（含 CI）里完整测试。

## 快速开始

```bash
cd engine

# 自检：Steam / CS2 cfg / 端口 / ffmpeg / 硬件编码器 / WGC 可用性
cargo run --features wgc -p gm-cli -- doctor

# 写入 CS2 的 GSI 配置（会自动探测 Steam 库）
cargo run -p gm-cli -- install

# 启动本地接收服务，实时打印识别到的事件
cargo run -p gm-cli -- serve

# 不开游戏也能验证规则：回放本地载荷
cargo run -p gm-cli -- replay testdata/match.json

# 实测画面捕获：帧率、资源释放、重启验证
cargo run --features wgc -p gm-cli -- capture --seconds 3

# 移除配置
cargo run -p gm-cli -- uninstall
```

`cargo run -p gm-cli -- serve` 启动后，重启 CS2（或在大厅重连服务器），
击杀/爆头/多杀/回合胜利会被实时识别并按合并规则攒成片段。

## 模块与职责

| crate | 职责 | 不认识什么 |
| --- | --- | --- |
| `gm-core` | 公共契约：`GameId`、`TriggerEvent`、`EngineConfig`、`Timestamp` | 任何具体游戏、任何 IO |
| `gm-trigger` | 游戏感知：GSI 服务、CS2 解析、`.cfg` 生成、事件总线 | 录制、文件、环形缓冲 |
| `gm-merge` | 事件合并状态机 + 时间轴打点（纯函数式，无 IO） | 捕获、ffmpeg、界面 |
| `gm-capture` | 分段环形缓冲、GoP 对齐、WGC 捕获、编码器探测、生命周期 | **任何游戏概念** |
| `gm-clips` | 片段库文件操作（扫描/读取/删除/路径校验） | UI 框架 |
| `gm-engine` | 编排：把上面几块缝成闭环，导出 MP4 + 元数据 | 进程外的世界 |
| `gm-cli` | 命令行入口 | — |

**关键约束**：`gm-capture` 里写 `use gm_trigger::...` 会**编译失败**。
解耦不是靠文档约束，而是靠 crate 边界强制。

## 画面捕获（WGC）

`gm-capture` 的 `wgc` 模块是 **Windows Graphics Capture 的真实实现**，不是占位：

| 能力 | 实现位置 | 说明 |
| --- | --- | --- |
| D3D11 设备 | `wgc::D3D11Context` | `BGRA_SUPPORT` + `VIDEO_SUPPORT`（硬件编码器需要） |
| 窗口/显示器捕获 | `IGraphicsCaptureItemInterop` | 按 **HWND / HMONITOR** 捕获，不按窗口标题（标题会变） |
| 按进程捕获 | `process::find_main_window` | 先按 exe 名拿 PID，再找属于该 PID 的可见顶层窗口 |
| 零拷贝取帧 | `WgcBackend::try_acquire_frame` | 直接返回 `ID3D11Texture2D`，不回读 CPU |
| 分辨率变化 | `WgcBackend::resize` | 帧池 `Recreate`，否则改画质后会持续抓不到帧 |
| 边框/指针 | `SetIsBorderRequired` / `SetIsCursorCaptureEnabled` | 关掉黄色捕获边框与鼠标指针 |
| 资源释放 | `WgcBackend::stop` | 停会话 → 放帧池 → flush 上下文 → 放设备，**顺序不能乱** |

### 探测编码器而不是硬编码

`encoder` 模块按 **NVENC → AMF → QSV → Media Foundation → libx264** 的顺序选型，
并且**做一次真实编码验证**：

```
"ffmpeg -encoders 里列出来" ≠ "这台机器上能跑"
```

显卡被别的程序占用、驱动过旧、多卡机器选错卡，都会让初始化失败。
不验证的话，用户会遇到「录完了但文件是空的」。验证方式是编码 0.1 秒 256×144 黑屏到 NUL，
只看退出码，开销约 100 ms。

导出片段本身走 `-c copy`（不重编码），因此保存高光不占 GPU 编码单元、不掉帧。

## 已验证的行为

两种特性配置下分别验证：

```bash
cargo test --workspace                          # 160 项
cargo test --workspace --features gm-capture/wgc # 178 项
```

真机集成验证（需要仓库自带的 ffmpeg）：

```bash
cargo run --example export_smoke -p gm-engine    # 真实分段 → MP4 + 元数据
cargo run --example encoder_probe --features wgc # 编码器探测（含真实编码验证）
cargo run --example wgc_smoke --features wgc     # WGC 启动/抓帧/停止/重启
```

`export_smoke` 的实际输出（本机 RTX 4050）：

```
✓ ffmpeg：.../tools/ffmpeg/ffmpeg.exe（仓库 tools/ffmpeg）
✓ 导出成功（耗时 140ms）
  ffprobe: codec_name=h264  width=640  height=360
           nb_frames=180  duration=6.000000
```

三段 2 秒视频用 `-c copy` 拼成 6 秒 180 帧——证明「环形缓冲 → 导出」这条链路
端到端可用，且没有重编码。

`encoder_probe` 的实际输出：

```
编码器：NVIDIA NVENC（发现 5 个，验证通过 4 个）
  · NVIDIA NVENC 验证通过
  · AMD AMF 初始化失败，已跳过：DLL amfrt64.dll failed to open
  · Intel QSV 验证通过
  · Media Foundation 验证通过
```

**AMF 被正确跳过**这件事本身就是证据：如果只检查 `ffmpeg -encoders` 列表，
AMF 会被选中然后录出空文件。

| 测试 | 证明什么 |
| --- | --- |
| `ring::memory_stays_constant_regardless_of_runtime` | 模拟 10 分钟录制（300 段），驻留段数与字节数不随运行时长增长 |
| `ring::pinned_segments_survive_eviction` | 导出期间的分段不会被缓存淘汰（否则会导出残缺文件） |
| `merge::ace_chain_stays_in_one_clip_up_to_ceiling` | 五杀合并为一段，且不超过硬上限 |
| `merge::split_at_ceiling_keeps_every_event` | 超长连杀切分时**不丢事件** |
| `cs2::auto_locks_first_steamid_and_filters_then_spectating` | 观战队友的五杀不会被当成自己的高光 |
| `process::memory_field_with_commas_does_not_break_parsing` | `tasklist` 输出的内存字段含逗号，不会把 PID 解析错位 |
| `lifecycle::game_exit_releases_after_delay_exactly_once` | 游戏退出后释放且只释放一次 |
| `orchestrator::game_exit_flushes_pending_and_releases_resources` | 退出瞬间的击杀不丢，且缓冲内存清零 |
| `orchestrator::attached_session_feeds_segments_into_ring_buffer` | 捕获会话产出的分段真的进了环形缓冲 |
| `encoder::encoder_args_include_bitrate_and_keyframe_interval` | GoP 参数 = fps × 秒数，硬件编码器要求 nv12 |
| `ffmpeg::locate_prefers_explicit_path` | 不可用的显式路径会被跳过而不是硬失败 |
| `gsi_server::auth_token_is_enforced` | GSI 的 Bearer 认证真的生效 |
| `gsi_server::occupied_port_moves_to_next` | 端口被占用时自动后移 |

## 端到端联调

```bash
# 起服务 + 用真实 HTTP 推送模拟一场比赛 + 断言
node e2e/serve-smoke.js
```

脚本会验证：首帧只报「已连接」、连杀合并而不碎片化、**观战队友数据被过滤**、
回合结算正确识别。这是发现「观战过滤在未配置 steamid 时失效」这个真实 bug 的测试。

## 配置

引擎配置集中在 `gm-core/src/config.rs`，进入引擎前一律经过 `EngineConfig::validate` 钳制：

| 字段 | 默认 | 范围 |
| --- | --- | --- |
| `ring.window` | 30 秒 | 30 ~ 120 秒 |
| `ring.target_bitrate` | 20 Mbps | 2 ~ 100 Mbps |
| `ring.fps` | 60 | 30 ~ 240 |
| `clustering.pre_roll` | 15 秒 | 1 ~ 120 秒 |
| `clustering.post_roll` | 5 秒 | 0 ~ 60 秒 |
| `clustering.extend_window` | 5 秒 | 0 ~ 60 秒 |
| `clustering.max_clip` | 120 秒 | ≥ pre+post，≤ 600 秒 |
| `clustering.cooldown` | 10 秒 | 任意 |
| `clustering.min_confidence` | 0.5 | 0 ~ 1 |

内存估算：`20 Mbps × 30 秒 ÷ 8 = 75 MB`（`RingBufferConfig::estimated_bytes`，有测试断言）。

## 输出格式

每个片段产出两个同名文件：

```
CS2_2026-12-04_22-30-00_五杀.mp4     # H.264 + AAC，faststart
CS2_2026-12-04_22-30-00_五杀.json    # 时间轴打点
```

元数据示例：

```json
{
  "schema_version": 1,
  "engine_version": "0.3.0",
  "game_id": "cs2",
  "clip_file": "CS2_2026-12-04_22-30-00_五杀.mp4",
  "started_at": 1796423400000000000,
  "duration_seconds": 26.0,
  "markers": [
    {
      "kind": "kill",
      "label": "击杀",
      "offset_seconds": 15.0,
      "at": 1796423415000000000,
      "confidence": 1.0,
      "priority": 50
    },
    {
      "kind": "multikill",
      "label": "5杀",
      "offset_seconds": 19.2,
      "at": 1796423419200000000,
      "confidence": 1.0,
      "priority": 85
    }
  ]
}
```

前端直接据此在进度条上打点（见 `../ui/src/components/ClipTimeline.tsx`）。

## 反作弊边界

明确**不做**的事：

- ❌ `ReadProcessMemory` 读游戏内存
- ❌ 向游戏进程注入 DLL
- ❌ Hook DirectX / Vulkan
- ❌ 模拟键鼠输入绕过检测

只做：

- ✅ 消费游戏**主动推给我们**的官方 GSI 数据
- ✅ 系统级画面捕获（WGC，外部捕获，非注入）
- ✅ 官方公开接口（如英雄联盟 Live Client Data API）

`TriggerBasis` 枚举只允许 6 种外部可观测来源，新增来源需要显式扩展该枚举。

## 已知边界

| 项 | 现状 |
| --- | --- |
| 整屏捕获权限 | 在受限会话（沙箱/服务上下文）里 WGC 会返回 `E_ACCESSDENIED`；真实桌面双击运行不受限。错误信息已明确提示原因 |
| WGC 帧 → ffmpeg 喂流 | `try_acquire_frame` 已返回 GPU 纹理；把它接到 ffmpeg 的 `-f d3d11`/NVENC 输入需要本机 ffmpeg 支持 `d3d11` 输入设备，属于下一步集成工作 |
| DDA / GDI 回退 | `CaptureBackend` 抽象已就绪，WGC 不可用时由上层选 `MockBackend`；DDA 实现未写 |
| 多音轨 | 依赖 ffmpeg 混流；轨道分离（游戏/麦克风/语音）在导出参数层实现，尚未接入 Rust 侧 |

## 与现有 .NET 实现的关系

`../src/` 下是 0.2.0 的 .NET 10 + WPF 实现，已实测可用的部分：

- 环形回放与 ffmpeg 硬件编码探测（NVENC/AMF/QSV 回退 libx264）
- WASAPI 多音轨采集与音画对齐
- 片段库、托盘、热键、日志

Rust 引擎的目标是**取代其游戏感知与合并逻辑**，同时复用已验证的 ffmpeg 调用方式
（`gm-engine/src/exporter.rs` 走的就是「分段 concat + `-c copy`」）。

两套实现可以并存：GSI 端口错开即可同时运行。
