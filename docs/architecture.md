# GameMoments 引擎架构

> 面向 Rust + Tauri 重构的引擎层设计说明。本文对应提示词「阶段一：系统架构与目录结构设计」，
> 并记录阶段二~四代码落地后的真实形态（不是纸面设计）。

---

## 1. 设计目标与硬约束

| 目标 | 落地手段 | 验证方式 |
| --- | --- | --- |
| 录制引擎不感知游戏 | `gm-capture` 里没有任何游戏概念，只吃「已编码分段」 | `cargo doc` 可见其公开 API 无游戏类型 |
| 新增游戏不改录制链路 | `GameTriggerProvider` trait + `TriggerEvent` 单一载体 | `gm-core` 内置 5 款游戏，录制层零改动 |
| 常驻内存恒定 | GoP 对齐的固定窗口环形缓冲，淘汰粒度是整段 | `ring::tests::memory_stays_constant_regardless_of_runtime` |
| 游戏退出必须彻底释放 | 显式生命周期状态机 + 缓冲兜底清理 | `lifecycle::tests::game_exit_releases_after_delay_exactly_once`、`orchestrator::tests::game_exit_flushes_pending_and_releases_resources` |
| 零注入、不读内存 | 只用官方 GSI 推送与公开接口；trait 里没有进程句柄参数 | 代码审查 + `TriggerBasis` 只允许 6 种外部可观测来源 |
| 只记录玩家本人 | `player.steamid` 校验（含首帧自动锁定） | `cs2::tests::auto_locks_first_steamid_and_filters_then_spectating` |

---

## 2. 模块交互流程

### 2.1 主数据流：从游戏到视频文件

```mermaid
flowchart TD
    subgraph game["游戏侧（不可控）"]
        CS2["CS2 进程"]
    end

    subgraph trigger["gm-trigger · 游戏感知层"]
        CFG["GsiConfigInstaller<br/>写 gamestate_integration_*.cfg"]
        SRV["GsiServer<br/>axum @ 127.0.0.1:48123"]
        ADP["Cs2GsiProvider<br/>解析 + 增量差分"]
        BUS["EventBus<br/>try_send 非阻塞"]
    end

    subgraph merge["gm-merge · 合并层"]
        MERGER["ClusteringEngine<br/>Debounce &amp; Extend"]
        MARKERS["TimelineMetadata<br/>时间轴打点"]
    end

    subgraph capture["gm-capture · 录制层（不认识游戏）"]
        RING["RingBuffer<br/>GoP 对齐 · 引用计数"]
        LIFE["CaptureLifecycle<br/>进程生命周期"]
    end

    subgraph engine["gm-engine · 编排层"]
        ORCH["Engine"]
        EXP["ClipExporter<br/>-c copy 拼接"]
    end

    CFG -.->|"生成配置"| CS2
    CS2 -->|"HTTP POST 状态 JSON"| SRV
    SRV -->|"先回 200 再入队"| ADP
    ADP -->|"TriggerEvent"| BUS
    BUS -->|"录制端只订阅"| MERGER
    MERGER -->|"冻结会话 [t0,t1]"| ORCH
    ORCH -->|"plan_save(t0,t1)"| RING
    RING -->|"锁定分段 + 关键帧对齐"| EXP
    EXP -->|"MP4 + 同名 .json"| OUT["片段库"]
    MARKERS --> EXP
    LIFE -->|"游戏退出 → 延迟 2s → 释放"| RING
```

**关键读法**：`gm-capture` 与 `gm-trigger` 之间**没有任何箭头**。它们互不相识，
唯一的交点在上层的 `Engine`。这就是「解耦触发与录制」在代码里的样子。

### 2.2 事件合并（Debounce & Extend）时序

```mermaid
sequenceDiagram
    participant P as CS2
    participant S as GsiServer
    participant A as Cs2GsiProvider
    participant M as ClusteringEngine
    participant R as RingBuffer

    Note over M: 初始无会话
    P->>S: POST round_kills 0→1 (T=100s)
    S-->>P: 200 OK（先回，避免超时降频）
    S->>A: 原始 JSON
    A->>M: TriggerEvent(Kill, T=100s)
    M->>M: 开启会话 [85s, 105s]
    Note over M: 前置 15s + 后置 5s

    P->>S: POST round_kills 1→2 (T=103s)
    S->>A: 原始 JSON
    A->>M: TriggerEvent(Kill, T=103s)
    M->>M: 103 ≤ 105+5 → 顺延到 108s，追加打点
    Note over M: 仍是一个会话，不产生碎片

    P->>S: POST round_kills 2→3 (T=106s)
    A->>M: TriggerEvent(Kill, T=106s)
    M->>M: 顺延到 111s

    loop 每 250ms
        M->>M: tick()
    end
    Note over M: 时钟到 112s：now ≥ 111s → 冻结
    M->>R: plan_save(85s, 111s)
    R-->>M: 关键帧对齐后的分段 + 打点
    Note over R: 分段被 Arc 锁定，<br/>导出期间不会被淘汰
```

### 2.3 生命周期与资源释放

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> Starting: GameStarted(cs2.exe)
    Starting --> Capturing: Ready
    Starting --> Failed: Failed(reason)
    Capturing --> Idle: GameExited（记倒计时）
    Capturing --> Idle: StopRequested
    Failed --> Idle: 立即释放
    note right of Idle
        倒计时 2s 后
        tick() → ReleaseAll
        （给编码器刷尾巴）
    end note
    note left of Failed
        任何离开
        Starting/Capturing 的路径
        都会触发 ReleaseAll
    end note
```

`Engine::on_game_exited` 还有一道**兜底**：即使状态机认为「无资源可释放」，
只要环形缓冲里还有数据，也会立即清空。这是防僵尸内存的最后一道防线。

---

### 2.4 画面捕获链路（WGC 真实实现）

```mermaid
flowchart LR
    subgraph win["Windows 系统"]
        GAME["游戏窗口<br/>HWND"]
        DWM["dwm.exe 合成器"]
    end

    subgraph wgc["gm-capture::wgc（wgc feature）"]
        D3D["D3D11Context<br/>BGRA + VIDEO_SUPPORT"]
        ITEM["IGraphicsCaptureItemInterop<br/>CreateForWindow / CreateForMonitor"]
        POOL["Direct3D11CaptureFramePool<br/>3 个缓冲"]
        SESS["GraphicsCaptureSession<br/>SetIsBorderRequired(false)"]
        TEX["ID3D11Texture2D<br/>GPU 纹理（零拷贝）"]
        RESIZE["resize()<br/>帧池 Recreate"]
    end

    subgraph proc["gm-capture::process"]
        PID["find_pid<br/>tasklist CSV 全量解析"]
        HWND["find_main_window<br/>按 PID 匹配窗口"]
    end

    GAME --> DWM
    DWM -->|"合成帧"| POOL
    PID --> HWND -->|"HWND"| ITEM
    D3D --> POOL
    ITEM -->|"GraphicsCaptureItem"| SESS
    POOL --> SESS --> TEX
    TEX -->|"分辨率变化"| RESIZE
    RESIZE --> POOL

    style TEX fill:#1e4620
    style PID fill:#3d2f1f
```

**两个踩过的坑（都写进了测试）**：

1. **按窗口标题匹配会失败**。标题在对局中会变成地图名，暂停时变成菜单文字。
   必须「exe 名 → PID → 属于该 PID 的可见顶层窗口」。
2. **`tasklist /FI` 在 Rust 子进程里不可靠**。同样的命令在 shell 里能过滤，
   以 argv 数组直接调用时返回 `No tasks are running`。
   改用「取完整 CSV 列表再内存比对」——顺带发现 CSV 的内存字段含逗号
   （`"219,428 K"`），简单按逗号切分会把 PID 解析成内存值。

### 2.5 编码链路（保底方案：读回 + 管道）

```mermaid
flowchart LR
    subgraph gpu["GPU 显存"]
        SRC["源纹理<br/>DEFAULT / BGRA8"]
        STG["暂存纹理<br/>STAGING / CPU_READ"]
    end

    subgraph cpu["CPU 内存"]
        PIX["BGRA 字节<br/>逐行去 padding"]
    end

    subgraph enc["编码"]
        STDIN["ffmpeg stdin<br/>-f rawvideo"]
        NVENC["NVENC / AMF / QSV"]
        FILE["MP4<br/>+faststart"]
    end

    SRC -->|"CopyResource"| STG
    STG -->|"Map READ"| PIX
    PIX -->|"write_all"| STDIN
    STDIN --> NVENC --> FILE

    STG -.->|"复用，不每帧重建"| STG

    style STG fill:#3d2f1f
    style PIX fill:#1e4620
```

**为什么不是 `ffmpeg.exe -f d3d11`**：跨进程传递 `ID3D11Texture2D` 指针不可行
（不同进程的 D3D11 设备不共享资源）。要走真零拷贝必须用 FFmpeg C API 的
`AV_HWDEVICE_TYPE_D3D11VA`，那需要 FFmpeg 开发头文件与 shared 库。

**保底方案的两个关键正确性点**：

1. **行距**：D3D11 每行对齐到 256 字节。1920 宽无 padding，1366 宽会被补齐。
   整块拷贝会得到倾斜画面——必须逐行拷贝。
2. **收尾**：不关 stdin，ffmpeg 不会写 `moov` box，MP4 无法播放。

### 2.6 资源释放顺序（WGC）

```
stop()
  ├─ ① session.Close()      ← 停止采集，不再有新帧
  ├─ ② frame_pool = None    ← 3 个 D3D11 纹理归还显存
  ├─ ③ context.Flush()      ← 确保 GPU 不再引用那些纹理
  └─ ④ d3d = None           ← 最后才放设备
```

顺序颠倒会怎样：先放设备 → 帧池析构时持有的纹理句柄已失效 → 显存不回收。
这正是商业录制软件「僵尸显存」的常见成因。

### 2.7 编码器选型

```mermaid
flowchart TD
    A["ffmpeg -encoders"] --> B{"列出 h264_nvenc /<br/>h264_amf / h264_qsv /<br/>h264_mf / libx264 ?"}
    B -->|"否"| C["跳过并记录原因"]
    B -->|"是"| D["真实编码验证<br/>0.1s 黑屏 → NUL"]
    D -->|"成功"| E["加入 verified"]
    D -->|"失败"| F["记录 stderr 首行<br/>（驱动旧/显卡被占用）"]
    E --> G["按优先级取第一个 verified"]
    F --> G
    G --> H["生成该厂商的专用参数<br/>NVENC: -preset p1 -rc cbr<br/>AMF: -quality balanced"]
```

关键点：**「列表里有」不等于「能跑」**。不做第二步验证，
用户就会遇到「录完了但文件是空的」。

---

## 3. 目录结构

```
GameMoments/
├─ engine/                          ← 新增：Rust 引擎工作区
│  ├─ Cargo.toml                    工作区定义（共享依赖与 profile）
│  ├─ crates/
│  │  ├─ gm-core/                   公共契约（无业务逻辑）
│  │  │  └─ src/
│  │  │     ├─ lib.rs               门面与 re-export
│  │  │     ├─ clock.rs             Timestamp / Clock / ManualClock
│  │  │     ├─ config.rs            RingBufferConfig / ClusteringConfig / EngineConfig
│  │  │     ├─ error.rs             EngineError（含「覆盖不足」等语义化变体）
│  │  │     ├─ event.rs             TriggerEvent / EventKind / EventSource
│  │  │     └─ game.rs              GameId / GameMeta / TriggerBasis / 内置目录
│  │  │
│  │  ├─ gm-trigger/                游戏感知层
│  │  │  └─ src/
│  │  │     ├─ provider.rs          GameTriggerProvider trait（新增游戏的唯一入口）
│  │  │     ├─ bus.rs               EventBus（非阻塞广播 + 丢弃计数）
│  │  │     ├─ gsi_cfg.rs           .cfg 生成 / Steam 探测 / 安装与卸载
│  │  │     ├─ gsi_server.rs        axum 回环服务（认证 / 端口后移 / 先回后处理）
│  │  │     └─ cs2.rs               GSI 解析 + 增量差分 + 观战过滤
│  │  │
│  │  ├─ gm-merge/                  事件合并与时间轴（纯状态机，无 IO）
│  │  │  └─ src/lib.rs              ClusteringEngine / MergeOutcome / TimelineMetadata
│  │  │
│  │  ├─ gm-capture/                录制层（完全不认识游戏）
│  │  │  └─ src/
│  │  │     ├─ segment.rs           分段与 GoP 元数据、时间轴索引
│  │  │     ├─ ring.rs              环形缓冲 + 引用计数锁定 + 导出规划
│  │  │     ├─ lifecycle.rs         进程生命周期状态机
│  │  │     ├─ capture.rs           捕获后端抽象 + MockBackend + FrameInfo
│  │  │     ├─ encoder.rs           硬件编码器探测（NVENC/AMF/QSV/MF/x264）
│  │  │     ├─ wgc.rs               ★ WGC 真实实现（wgc feature）
│  │  │     ├─ readback.rs          ★ STAGING 纹理读回（wgc feature）
│  │  │     ├─ monitor.rs           ★ 显示器枚举（wgc feature）
│  │  │     └─ process.rs           ★ 进程/窗口查找（wgc feature）
│  │  │  └─ examples/
│  │  │     ├─ wgc_smoke.rs         真机冒烟：启动/抓帧/停止/重启
│  │  │     └─ wgc_window_smoke.rs  窗口捕获路径验证
│  │  │
│  │  ├─ gm-engine/                 编排层（唯一同时知道「游戏」与「录制」的地方）
│  │  │  └─ src/
│  │  │     ├─ orchestrator.rs      Engine：全链路缝合 + 快照
│  │  │     ├─ session.rs           ★ 采集会话：捕获 → 分段 → 缓冲
│  │  │     ├─ pipeline.rs          ★ 编码管道：BGRA → ffmpeg stdin → MP4
│  │  │     ├─ ffmpeg.rs            ffmpeg 定位（程序目录/环境变量/逐级向上/PATH）
│  │  │     ├─ exporter.rs          ffmpeg -c copy 拼接 + 元数据落盘
│  │  │     └─ naming.rs            Windows 安全命名 + 时间戳格式化
│  │  │  └─ examples/
│  │  │     ├─ pipeline_smoke.rs    合成帧 → MP4（不需捕获权限，验证编码链路）
│  │  │     ├─ capture_to_mp4.rs    真实捕获 → MP4（需桌面权限）
│  │  │     ├─ export_smoke.rs      真实分段 → MP4 + 元数据
│  │  │     └─ encoder_probe.rs     编码器探测真机验证
│  │  │
│  │  ├─ gm-clips/                  片段库文件操作（与 UI 无关）
│  │  └─ gm-cli/                    命令行（install/uninstall/serve/doctor/replay/capture）
│  │
│  └─ e2e/
│     └─ serve-smoke.js             端到端联调：起服务 + 模拟真实比赛推送 + 断言
│
├─ src/                             ← 现有 .NET 实现（保留，逐步被引擎取代）
│  ├─ GameMoments.App/              WPF 界面
│  ├─ GameMoments.Core/             现有捕获/录制/游戏识别
│  └─ GameMoments.Cli/              现有诊断工具
│
├─ ui/                              Tauri + React 前端
│  ├─ src/components/ClipTimeline.tsx     时间轴打点（含车道算法）
│  └─ src-tauri/src/lib.rs                command 注册（薄转发层）
│
└─ docs/
   └─ architecture.md               ← 本文
```

### 为什么是「多 crate」而不是「单 crate 多模块」

| 方案 | 优点 | 缺点 | 结论 |
| --- | --- | --- | --- |
| 单 crate 多模块 | 编译快、改动方便 | 模块间可以随意互相引用，解耦靠自觉 | ✗ |
| 多 crate 工作区 | **编译器强制**边界：`gm-capture` 无法 `use gm-trigger`；可独立测试与复用 | 略多样板 | ✓ 采用 |

`gm-capture` 想在代码里引用 CS2 的任何类型都会**编译失败**——这比写在文档里的
「请勿耦合」有用得多。

---

## 4. 关键设计决策记录

### 4.1 为什么用「已编码分段」而不是内存里的 AVPacket 队列

提示词要求「内存环形缓冲存 AVPacket」。实际落地时改为**以 GoP 为单位的分段**，原因：

1. **可直接 `-c copy` 导出**。裸 AVPacket 队列必须自己写 mp4 muxer，或者在导出时
   重新封装——两者的代码量与出错面都远大于分段 + ffmpeg concat。
2. **淘汰天然对齐关键帧**。AVPacket 队列淘汰时若切在 GOP 中间，剩余部分无法解码。
3. **内存占用同样恒定**。`RingBuffer` 的窗口淘汰与提示词目标一致，
   且 1080p60/20Mbps/30s ≈ 75 MB 的估算仍成立（`RingBufferConfig::estimated_bytes` 有对应测试）。

代价：导出起点误差 ≤ 一个 GoP（默认 2 秒）。这个误差是**有上界且可预测**的，
优于「误差随缓冲时长漂移」的方案。

### 4.2 为什么合并与录制要用「同一份时钟」

`Engine` 与 `ClusteringEngine` 共享 `Arc<C: Clock>`。若各自持有时钟，
测试里「推进 3 秒」只会影响其中一个，`now ≥ end` 的判定就不可复现。
共享之后，`ManualClock` 一拨，两边同时生效，所有时序测试都是确定性的。

### 4.3 为什么事件总线用 `try_send` 而不是 `await`

GSI 是**游戏主动推给我们**的。若通道满时阻塞，接收端变慢会反压到 HTTP handler，
进而让 CS2 判定推送超时、降频甚至停推——录制就彻底失效了。
所以满队列时丢弃并计数，宁可少一帧，也不让游戏侧感知到我们的存在。

### 4.4 为什么「缓冲不够」不直接报错

第一版 `plan_save` 在 `[t-15s, t+5s]` 超出缓冲时返回错误。联调发现这会让
「刚开录第 3 秒就击杀」完全录不到。改为 `plan_save_clamped`：
把区间收拢到缓冲实际覆盖范围，**能录多少录多少**，只有完全无交集才失败。
手工保存同理。

---

## 5. 扩展新游戏的步骤

以接入《无畏契约》为例（无官方事件 API，走画面识别）：

```
1. 在 gm-core/game.rs 的 builtin_games() 里已有 valorant 条目（trigger_bases: [ComputerVision]）

2. 在 gm-trigger 下新建 src/valorant.rs，实现 GameTriggerProvider：

   pub struct ValorantCvProvider { game: GameMeta, /* ROI 截图器、模型句柄 */ }

   impl GameTriggerProvider for ValorantCvProvider {
       fn game(&self) -> &GameMeta { &self.game }
       fn basis(&self) -> TriggerBasis { TriggerBasis::ComputerVision }
       fn start(&mut self) -> EngineResult<()> { /* 加载 ONNX 模型 */ }
       fn stop(&mut self) { /* 释放模型与显存 */ }
       fn poll_events(&mut self, out: &mut Vec<TriggerEvent>) {
           // 从 WGC 纹理裁 ROI → 推理 → 产出 TriggerEvent
           // 置信度按模型输出设置；gm-merge 会用 min_confidence 过滤
       }
       fn status(&self) -> ProviderStatus { /* ... */ }
   }

3. 录制链路：零改动。
   - 环形缓冲、合并、导出、命名、生命周期全部复用；
   - 置信度阈值由 ClusteringConfig::min_confidence 统一约束，
     避免识别类事件淹没官方数据的片段。
```

**唯一需要新增的依赖**是图像推理（`ort` 或 `tract`）与 ROI 裁切
（`ID3D11DeviceContext::CopySubresourceRegion`）。这部分被隔离在新 provider 内，
不会泄漏到已有模块。

---

## 6. 已知边界

诚实记录：哪些是真跑通的，哪些是抽象就绪但还没接完。

| 项 | 状态 | 说明 |
| --- | --- | --- |
| WGC 捕获 | ✅ 已实现并编译验证 | 设备/帧池/会话/取帧/分辨率重建/释放顺序全部就位 |
| **纹理读回** | ✅ 已实现并测试 | STAGING + CopyResource + 逐行去 padding（有数学单测） |
| **编码管道** | ✅ 真机验证出片 | 合成帧 90 帧 → ffprobe 确认 h264/90 帧/3.0 秒/1280×720 |
| 进程/窗口查找 | ✅ 已实现并测试 | 修掉了 `tasklist /FI` 与 CSV 逗号两个真实 bug |
| 编码器探测 | ✅ 真机验证 | NVENC 选中、AMF 因缺 DLL 被正确跳过、QSV/MF 通过 |
| ffmpeg 定位 | ✅ 已实现并测试 | 程序目录 / 环境变量 / 逐级向上 / PATH，每步都实际执行验证 |
| 分段 → MP4 导出 | ✅ 真机验证 | ffprobe 确认 `h264` / `180 帧` / `duration=6.0`，三段拼接正确且未重编码 |
| 捕获 → 环形缓冲 | ✅ 已接通并测试 | `CaptureSession` 产出分段，`Engine::tick` 自动吸收 |
| WGC 真机抓帧 | ⚠️ 环境受限 | 本机沙箱会话下整屏捕获返回 `E_ACCESSDENIED`；真实桌面双击运行不受限 |
| 零拷贝编码 | ⏳ 未做 | 需 `ffmpeg-next` + FFmpeg 开发头文件；当前用保底方案 |
| DDA / GDI 回退 | ⏳ 未写 | `CaptureBackend` 抽象就绪；WGC 不可用时当前落到 `MockBackend` |
| 多音轨 | ⏳ 未接 Rust 侧 | 依赖 ffmpeg 混流；轨道分离在导出参数层实现 |
| Tauri 前端 | ✅ 骨架可构建 | `tsc` 零错误、`vite build` 通过、时间轴算法单测 7 项 |

### 为什么「导出已通」而不是「只写了代码」

判定标准不是「能编译」，而是**用真实 ffmpeg 跑一遍并检查产物**：

```
生成 3 个真实 2 秒视频分段（红/绿/蓝，便于确认顺序）
  → 用 ClipExporter 拼接
  → ffprobe 验证：codec=h264, 640x360, nb_frames=180, duration=6.000000
```

180 帧 = 3 段 × 2 秒 × 30fps，说明拼接既没丢段也没重复。
`-c copy` 意味着全程零重编码——这是「保存高光不占 GPU」的前提。
