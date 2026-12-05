import { useState } from "react";
import { ClipLibrary } from "./components/ClipLibrary";
import { EngineStatusPanel } from "./components/EngineStatusPanel";

type Tab = "library" | "settings" | "logs";

export default function App() {
  const [tab, setTab] = useState<Tab>("library");

  return (
    <div className="app">
      <nav className="app-nav">
        <strong className="app-title">GameMoments</strong>
        <button
          type="button"
          className={tab === "library" ? "is-active" : ""}
          onClick={() => setTab("library")}
        >
          精彩时刻
        </button>
        <button
          type="button"
          className={tab === "settings" ? "is-active" : ""}
          onClick={() => setTab("settings")}
        >
          设置
        </button>
        <button
          type="button"
          className={tab === "logs" ? "is-active" : ""}
          onClick={() => setTab("logs")}
        >
          日志
        </button>
      </nav>

      <main className="app-main">
        <EngineStatusPanel />

        {tab === "library" && <ClipLibrary />}

        {tab === "settings" && (
          <section className="placeholder">
            <h2>设置</h2>
            <p>
              设置项与引擎 <code>EngineConfig</code> 一一对应：环形缓存时长（30~120 秒）、
              事件前/后时长、合并窗口、冷却时间、置信度阈值、逐事件类型开关、输出目录。
            </p>
            <p className="hint">
              这些字段在 <code>gm-core/src/config.rs</code> 中定义，并带有范围钳制
              （<code>EngineConfig::validate</code>），因此即使手工改坏配置文件也不会让引擎崩溃。
            </p>
          </section>
        )}

        {tab === "logs" && (
          <section className="placeholder">
            <h2>日志</h2>
            <p>
              引擎使用 <code>tracing</code> 输出结构化日志；命令行运行时用{" "}
              <code>RUST_LOG=debug gm serve</code> 可见完整事件流水。
            </p>
            <p className="hint">
              日志只记录事件类型、时间与判定结论，不记录窗口标题、账号或画面内容。
            </p>
          </section>
        )}
      </main>
    </div>
  );
}
