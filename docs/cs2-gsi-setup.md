# CS2 GSI 联调操作手册

从零到「游戏里打出击杀、终端里看到事件」的完整步骤。

---

## 一、配置文件（已为你生成并安装）

**位置**（本机已确认）：

```
D:\Steam\steamapps\common\Counter-Strike Global Offensive\game\csgo\cfg\gamestate_integration_autoclip.cfg
```

**内容**：

```
"GameMoments Integration"
{
    "uri"           "http://127.0.0.1:48123/"
    "timeout"       "1.00"
    "buffer"        "0.10"
    "throttle"      "0.10"
    "heartbeat"     "10.00"
    "data"
    {
        "player_id"            "1"
        "player_state"         "1"
        "player_weapons"       "0"
        "player_match_stats"   "1"
        "round"                "1"
        "map"                  "1"
        "provider"             "1"
    }
}
```

### 每个参数为什么是这个值

| 参数 | 值 | 说明 |
| --- | --- | --- |
| `uri` | `http://127.0.0.1:48123/` | 只绑回环地址，局域网访问不到。端口要与 `gm serve --port` 一致 |
| `timeout` | 1.0 | CS2 在多少秒内没拿到 2xx 就判超时。服务端只入队就返回，远快于此 |
| `buffer` | **0.1** | **事件合并窗口**，不是缓存时长。设大 → 事件延迟推送，高光时间轴整体错位。这是最容易搞错的参数 |
| `throttle` | 0.1 | 两次请求的最小间隔，即最多 10 次/秒。够捕捉击杀，又不会刷爆 |
| `heartbeat` | 10.0 | 无变化时的保活间隔，兼作「事件源是否连通」探测 |
| `data.*` | 见上 | 只订阅需要的块。`player_weapons` 关闭以减小载荷；`provider` 必须开（校验 appid 与 steamid） |

### 不要加的东西

- **`auth` 块**：本模板没启用 Bearer 认证（单人本机使用没必要）。若你要启用，`auth` 必须与 `data` **同级**，不能放进 `data` 里面——放错位置 CS2 读不到 token，认证会永远失败。
- **`phase_countdowns`**：未在本机已有的实测配置中出现过，不确定 CS2 是否支持。加了无效字段可能导致整份配置被判非法。
- **`round.phase_started`**：**CS2 的 round 块根本没有回合序号字段**。不要依赖它判断「是不是新回合」。

### 与现有配置的关系

你的 `cfg` 目录里已有两份实测运行的配置：

- `gamestate_integration_steelseries.cfg` → 端口 8864
- `gamestate_integration_pwa.cfg` → 端口 55599

CS2 **会同时加载所有** `gamestate_integration_*.cfg`，它们互不冲突（各推各的端口）。
本模板用 48123，不会打架。

---

## 二、启动监听服务

```bash
cd D:\dsh\default-workspace\GameMoments\engine

# 构建（首次需要）
cargo build -p gm-cli

# 启动监听
cargo run -p gm-cli -- serve
```

看到这行就说明服务起来了：

```
GSI 接收服务已启动：http://127.0.0.1:48123/
等待游戏推送…（Ctrl+C 退出）
```

### 端口被占用怎么办

服务会自动向后试 8 个端口（48123 → 48131），并把实际端口打印出来。
**如果换了端口，要同步改 .cfg 文件里的 `uri`**，否则 CS2 会推到旧端口。

### 只想改端口

```bash
cargo run -p gm-cli -- serve --port 48888
```

同时把 cfg 的 `uri` 改成 `http://127.0.0.1:48888/`。

---

## 三、验证数据能通

### 第一步：不开游戏，用回放验证规则

```bash
cargo run -p gm-cli -- replay testdata/sample.json
```

或者用端到端脚本（会自己起服务并模拟推送）：

```bash
node e2e/gsi-protocol.js
```

预期输出包含：事件源已连接 / 击杀 / 爆头 / 回合胜利 / 安放目标 / 目标引爆。

### 第二步：开游戏

1. **完全退出 CS2**（不只是退到桌面，要从任务管理器确认进程没了）
2. 重新启动 CS2
3. 进一张图（创意工坊单人图也行）
4. 观察 `gm serve` 的终端

**成功的标志**：

```
[12345] 事件源已连接     诊断事件（不录制）  (游戏状态集成（GSI）)
```

这行一出现，说明 CS2 已经找到你的服务并推送了第一帧。

### 没反应怎么排查

| 现象 | 检查 |
| --- | --- |
| 完全没输出 | ① 服务是不是真起来了（浏览器打开 `http://127.0.0.1:48123/` 应返回 405 或 200）② cfg 文件名必须以 `gamestate_integration_` 开头、`.cfg` 结尾 ③ 游戏是否**完全重启**（CS2 只在启动时扫 cfg 目录） |
| 有输出但报解析失败 | 贴出错误信息，多半是字段结构变化 |
| 服务启动失败 | 端口被占用，换 `--port` |

---

## 四、测试事件识别

进游戏后按下面顺序操作，观察终端输出：

| 操作 | 预期输出 |
| --- | --- |
| 买枪、走动 | 无输出（正常，这些不触发录制） |
| 打死一个敌人 | `击杀` → `开启会话 s00000x` |
| 连续打死 2~3 个 | 第 2 个起显示 `顺延到 ...`（合并成一段，不是碎片） |
| 爆头击杀 | `爆头击杀` |
| 拆包 / 埋包 | `安放目标` / `拆除目标` |
| 回合结束 | `回合胜利` 或 `回合失利` |
| 观战队友 | **应该有输出被过滤**——队友的击杀不会被记成你的 |

最后一条是重点：本引擎会校验 `player.steamid`，首次收到数据时会**自动锁定**你的 SteamID，
之后遇到别的 steamid 一律忽略。如果你发现观战队友的击杀被记成了自己的，那是 bug，请告诉我。

---

## 五、完整链路（录制 + 自动高光）

目前 `serve` 只跑**事件识别**，不录像。要录像需要另一条命令：

```bash
# 终端 A：录制画面
cargo run -p gm-cli --features wgc -- record --seconds 30

# 终端 B：接收事件
cargo run -p gm-cli -- serve
```

**注意**：两条命令目前还没有自动串联（事件触发 → 从环形缓冲导出高光）。
这是下一步工作：把 `Engine` 的编排层接到 CLI 上，实现：

1. `serve` 持续接收 GSI 事件
2. 同时 `record` 在后台滚动录制到环形缓冲
3. 事件到达 → 合并状态机攒出会话 → 从缓冲导出 [事件前 15s, 事件后 5s]
4. 产出 `CS2_日期_时间_事件.mp4` + 同名 `.json` 打点

引擎层的所有零件都已就位（`Engine` / `SessionConfig` / `ClusteringEngine` / `ClipExporter`），
只差把它们组装进一个长期运行的服务循环。

---

## 六、已知限制

| 项 | 状态 |
| --- | --- |
| 整屏捕获权限 | 沙箱/服务会话下 WGC 返回 `E_ACCESSDENIED`；桌面双击运行不受限 |
| GSI 与录制串联 | 未接（见第五节） |
| 硬件编码 | 已验证 NVENC 可用（本机 RTX 4050） |
| 编码管道 | 已验证可出片（合成帧 90 帧 → ffprobe 校验通过） |

---

## 附：本机环境信息

```
Steam：        D:\Steam（3 个库目录）
CS2 cfg：      D:\Steam\steamapps\common\Counter-Strike Global Offensive\game\csgo\cfg
ffmpeg：       GameMoments\tools\ffmpeg\ffmpeg.exe（内置）
编码器：       h264_nvenc（已验证）+ h264_qsv / h264_mf / libx264
显示器：       1 块，1920×1080
端口：         48123（可用）
```

**注意**：本机有安全软件会拦截**未签名的 Rust 新进程**写 `D:\Steam\...`。
`gm install` 直接调用会失败（`os error 5`），但用 bash/cp 写入同一目录正常。
如果 `gm install` 报拒绝访问，手动复制配置文件即可：

```bash
cp engine/target/gsi_autoclip.cfg "D:/Steam/steamapps/common/Counter-Strike Global Offensive/game/csgo/cfg/"
```
