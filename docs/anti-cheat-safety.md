# 反作弊安全性说明

针对「这个工具会不会导致 CS2 封号 / 红锁」的正式回答。

**结论先行：不会。** 依据与边界如下。

---

## 一、VAC 的判定标准（Valve 官方原文）

来自 [Steam 支持：I've been VAC banned](https://help.steampowered.com/en/faqs/view/647C-5CC1-7EA9-3C29)：

> VAC bans are applied when an account ... connects to a VAC-secured server while running
> **cheat software**.
>
> Valve Anti-Cheat regularly checks the game files of all users connected to Valve's servers
> to ensure third party software is not being used which **gives players an advantage**.
> If software of this kind is detected a VAC ban will be issued.

**判据是「是否提供竞技优势」，不是「是否运行了第三方程序」。**

同一页的另一条也很重要：

> VAC bans are permanent, non-negotiable, and cannot be removed by Steam Support.
> If a VAC ban is determined to have been issued incorrectly it will be automatically removed.

意思是：误判会由 VAC 团队自动移除，但**不通过人工申诉**。所以「我们没用作弊手段」这件事必须有据可查——下面第二节就是证据。

---

## 二、本工具实际做了什么（代码级审计）

### 与游戏的全部交互路径

| 路径 | 方式 | 说明 |
| --- | --- | --- |
| 读游戏状态 | **GSI**（游戏主动 HTTP POST 推给我们） | Valve 官方功能，见第三节 |
| 读画面 | **WGC**（`Windows.Graphics.Capture`） | 微软官方 API，dwm 合成器在系统侧把画面送到我们创建的纹理 |
| 查进程是否存在 | `tasklist` 读进程名 | 与任务管理器同类操作，只读进程列表 |
| 枚举显示器 | `EnumDisplayMonitors` | 公开 API |

### 代码审计结果（可复核）

```bash
cd engine

# 1. 读进程内存：零
grep -rn "ReadProcessMemory\|WriteProcessMemory\|VirtualQueryEx" crates/
# → 只在注释里出现「不使用」字样，无实际调用

# 2. 注入：零
grep -rn "CreateRemoteThread\|SetWindowsHookEx\|VirtualAllocEx\|LoadLibrary" crates/
# → 无输出

# 3. 模拟输入（自瞄/宏）：零
grep -rn "SendInput\|keybd_event\|mouse_event\|PostMessage" crates/
# → 无输出

# 4. 图形 API Hook：零
grep -rn "Detour\|MinHook\|IDXGISwapChain.*Hook" crates/
# → 无输出

# 5. 对外网络请求：零（除了本地回环）
grep -rn "reqwest\|hyper::Client" crates/
# → 只在测试里有本地 TCP 连接
```

### 明确不做的事

- ❌ `ReadProcessMemory` 读游戏内存
- ❌ 向游戏进程注入 DLL
- ❌ Hook DirectX / Vulkan
- ❌ 模拟键鼠输入
- ❌ 修改游戏文件
- ❌ 读写游戏进程的任何内存
- ❌ 联网上传任何数据

**为什么这些是红线**：它们要么直接提供竞技优势（自瞄、透墙），要么是作弊软件的典型载荷方式（注入 + Hook）。VAC 检测的正是这些。

---

## 三、GSI 是 Valve 官方支持的功能

来自 [Valve 开发者文档：CS:GO Game State Integration](https://developer.valvesoftware.com/wiki/Counter-Strike:_Global_Offensive_Game_State_Integration)：

> There are many ways for third parties to integrate their services with the game:
> activate stage lighting and pyrotechnics during a competitive match,
> activate lighting or haptic elements in peripherals,
> complement streaming overlay with custom interactive graphics,
> **collect all game state changes to annotate recorded VODs**, etc.
>
> The game client by default can expose all game state, and send an update notification
> as soon as the client game state changes, to any local or remote HTTP POST endpoint.

最后一句**逐字对应本工具的用途**：

> collect all game state changes to **annotate recorded VODs**

我们做的正是「收集游戏状态变化，给录制的视频打标注」。这是 Valve 写在文档里的支持场景，不是灰色地带。

### 生态佐证

你的 CS2 目录里已经有两份 GSI 配置在跑：

- `gamestate_integration_steelseries.cfg` → SteelSeries 官方驱动
- `gamestate_integration_pwa.cfg` → PWS/PWA 平台

SteelSeries GG、Overwolf 这类带 GSI + 画面捕获的软件是数百万玩家在用的商业产品，
没有因此被封。

---

## 四、红锁（Trade Lock / 交易封禁）

「红锁」通常指 Steam 账户被限制交易，**与本工具无关**。它的常见原因是：

- 账户被 VAC / 游戏封禁（连带影响）
- 支付争议 / 退款滥用
- 账户安全异常（异地登录、被盗）
- 使用未授权的第三方交易工具

本工具不涉及交易、不访问 Steam 账户、不联网，与红锁路径**没有任何交集**。

---

## 五、真正需要注意的风险点

### ⚠️ 风险 1：`-allow_third_party_software` 启动项

CS2 默认运行在 **Trusted 模式**，会限制第三方程序对游戏的图形访问。
某些工具（如 OBS 的 Game Capture）需要加启动项 `-allow_third_party_software` 才能抓到画面。

**加了会怎样**：脱离 Trusted 模式，社区反馈可能**随时间影响 Trust Factor**
（匹配质量相关，不是封号）。Valve 未公开 Trust Factor 的具体算法。

**本工具需要加吗？**

**不需要。** 我们用的是 WGC，它在 Trusted 模式下也能工作——
WGC 是系统级合成器捕获，不注入游戏进程，不属于 Trusted 模式要拦截的「注入类」访问。

如果实测发现 WGC 抓 CS2 是黑屏，先确认是不是全屏独占/DRM 场景，
**不要急着加这个启动项**。加了也不是封号，但会引入不必要的 Trust Factor 风险。

### ⚠️ 风险 2：把它改造成作弊工具

如果有人在这个代码基础上加「读内存拿敌人坐标」「自瞄」「透墙」，
那就**真的会封号**。当前架构是干净的，但这个边界必须守住：

- `TriggerBasis` 枚举只允许 6 种外部可观测来源（GSI / 官方 API / 日志 / 画面识别 / 音频 / 手动）
- 画面识别（未来支持 Valorant/Apex 用）只能读**屏幕像素**，不能读进程内存
- 任何新增的「读内存」代码都应当被 code review 直接拒绝

### ⚠️ 风险 3：第三方整合包

如果你从别处下载「GameMoments 增强版」，里面可能被塞了别的 DLL。
**只从本仓库构建**，或者核对构建产物的哈希。

---

## 六、如果仍然担心，可以这样降低风险

| 做法 | 说明 |
| --- | --- |
| 先在**离线/创意工坊地图**测 | 零风险验证功能是否正常 |
| 用**小号**跑首次全流程 | 心理安慰，但确实隔离了风险 |
| 只开 `gm serve`（事件识别） | 完全不接触画面，只收 GSI 的 HTTP 推送——这是 Valve 明确支持的路径 |
| 不开画面录制 | 如果只用事件识别 + 手动剪辑，连 WGC 都不需要 |
| 保留代码审计记录 | 万一被误判，第二节的 grep 结果就是申诉材料（虽然 VAC 不走人工申诉，但可作公开自证） |

---

## 七、说实话的部分

**我不能给出 100% 保证。** 原因：

1. Valve 不公开 VAC 的检测规则，任何「绝对安全」的承诺都是不负责任的。
2. 有玩家报告过**误封**（Valve 说会自动移除，但过程不透明）。
3. 你的机器上装了其他软件（SteelSeries、Kaspersky、电脑管家等），
   风险来自**整个软件组合**，不是单一工具。

**我能保证的是**：本工具的代码里没有作弊能力，用的是 Valve 与微软官方文档化的 API，
用途（录制自己打游戏的精彩片段）是 Valve 文档明确列出的支持场景。

基于以上，**正常使用导致 VAC 封号的概率极低，但不是数学意义上的零**。

如果你要更保守：只开 `gm serve` 收 GSI 事件、不做画面捕获，
那连「第三方程序访问图形」这个环节都不存在，风险进一步降低。

---

## 参考

- [Steam 支持：I've been VAC banned](https://help.steampowered.com/en/faqs/view/647C-5CC1-7EA9-3C29)
- [Valve 开发者文档：CS:GO Game State Integration](https://developer.valvesoftware.com/wiki/Counter-Strike:_Global_Offensive_Game_State_Integration)
- [Steam 支持：Valve Anti-Cheat (VAC) System](https://help.steampowered.com/en/faqs/view/571A-97DA-70E9-FF74)
- [Microsoft：Windows.Graphics.Capture 命名空间](https://learn.microsoft.com/en-us/uwp/api/windows.graphics.capture)

> 本文档基于 2026-12 可查到的公开资料。Valve 政策可能变化，重要决策请以官方页面为准。
