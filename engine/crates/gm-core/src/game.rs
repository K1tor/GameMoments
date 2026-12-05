//! 游戏标识与静态元数据。
//!
//! 录制引擎只认识 [`GameId`]（一个不透明字符串），因此新增游戏支持无需改动采集与编码链路；
//! [`GameMeta`] 只服务于「进程匹配」「界面展示」「事件源选型」这三件事。

use core::fmt;

use serde::{Deserialize, Serialize};

/// 不透明的游戏标识，例如 `cs2`、`dota2`、`valorant`。
///
/// 构造时做轻量规范化（trim + 小写 + 仅允许 `[a-z0-9_-]`），
/// 保证它可以安全地出现在文件名、注册表键、配置段落与 JSON 字段里。
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct GameId(String);

impl GameId {
    /// 内置：反恐精英 2。
    pub const CS2: &'static str = "cs2";
    /// 内置：Dota 2（未来接入 GSI）。
    pub const DOTA2: &'static str = "dota2";

    /// 规范化并构造；空串或含非法字符时返回 `None`。
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let normalized: String = raw.trim().to_ascii_lowercase();
        if normalized.is_empty() || normalized.len() > 48 {
            return None;
        }
        if !normalized
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return None;
        }
        Some(Self(normalized))
    }

    /// 直接以字面量构造，非规范输入会被静默丢弃为 `None`。
    #[must_use]
    pub fn new(raw: impl AsRef<str>) -> Option<Self> {
        Self::parse(raw.as_ref())
    }

    /// 取出内部字符串。
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for GameId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for GameId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "GameId({})", self.0)
    }
}

/// 事件源类型。
///
/// **安全边界**：只允许下表这些「外部可观测」来源。任何需要注入 DLL、
/// 读取游戏进程内存、Hook 图形 API 的手段都不属于允许集合。
///
/// # 为什么这条边界重要
///
/// VAC 的判据是「是否给玩家带来竞技优势」（见 Valve 官方说明）。
/// 本项目的合法性建立在一个事实上：**它没有任何作弊能力**。
///
/// 一旦有人往这个枚举里加「内存读取」类的变体，整个项目就从
/// 「录制工具」变成「作弊工具」，性质完全不同。
///
/// 新增变体前请确认：
/// * 数据来自**游戏主动提供**或**公开接口**；
/// * 不涉及进程内存读写；
/// * 不涉及代码注入或 API Hook。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerBasis {
    /// 游戏官方 Game State Integration（CS2 / Dota 2 的 `gamestate_integration_*.cfg`）。
    ///
    /// Valve 官方文档明确把「收集游戏状态变化以标注录制视频」列为支持场景。
    Gsi,
    /// 游戏官方 HTTP / WebSocket 数据接口（如英雄联盟 Live Client Data API）。
    OfficialApi,
    /// 游戏官方公开日志或回放文件。
    LogFile,
    /// 仅基于捕获画面的图像识别（ROI 模板匹配 / ONNX）。
    ///
    /// **只读屏幕像素**，不读进程内存。
    ComputerVision,
    /// 仅基于音频特征。
    Audio,
    /// 用户手动触发（热键）。
    Manual,
}

impl TriggerBasis {
    /// 展示名。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Gsi => "游戏状态集成（GSI）",
            Self::OfficialApi => "官方数据接口",
            Self::LogFile => "官方日志/回放",
            Self::ComputerVision => "画面识别",
            Self::Audio => "音频识别",
            Self::Manual => "手动触发",
        }
    }

    /// 是否由游戏直接给出可信数据（用于设置置信度默认值）。
    #[must_use]
    pub const fn is_authoritative(self) -> bool {
        matches!(self, Self::Gsi | Self::OfficialApi | Self::LogFile)
    }
}

/// 一款游戏的静态描述。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GameMeta {
    /// 稳定的内部标识。
    pub id: GameId,
    /// 界面展示名。
    pub display_name: String,
    /// Steam AppID；非 Steam 游戏为 0。
    pub steam_app_id: u32,
    /// 用于进程匹配的可执行文件名（全部小写，含 `.exe`）。
    pub executables: Vec<String>,
    /// 该游戏可用的事件源（按优先级排序）。
    pub trigger_bases: Vec<TriggerBasis>,
    /// 是否已接通真实事件识别；`false` 表示仅支持检测 + 手动/整局录制。
    pub supports_event_detection: bool,
}

impl GameMeta {
    /// 判断某个进程名是否属于本游戏。
    #[must_use]
    pub fn matches_process(&self, exe_name: &str) -> bool {
        let needle = exe_name.trim().to_ascii_lowercase();
        self.executables.iter().any(|candidate| candidate == &needle)
    }

    /// 该游戏首选事件源。
    #[must_use]
    pub fn primary_basis(&self) -> Option<TriggerBasis> {
        self.trigger_bases.first().copied()
    }
}

/// 内置游戏目录。
///
/// 新增游戏只需要在这里加一条 [`GameMeta`] 并实现对应的
/// [`crate::event::TriggerEvent`] 生产端（一个 `GameTriggerProvider`），
/// 录制链路完全不用改动。
#[must_use]
pub fn builtin_games() -> Vec<GameMeta> {
    vec![
        GameMeta {
            id: GameId::parse(GameId::CS2).expect("内置 id 必须合法"),
            display_name: "反恐精英 2".to_owned(),
            steam_app_id: 730,
            executables: vec!["cs2.exe".to_owned()],
            trigger_bases: vec![TriggerBasis::Gsi],
            supports_event_detection: true,
        },
        GameMeta {
            id: GameId::parse(GameId::DOTA2).expect("内置 id 必须合法"),
            display_name: "Dota 2".to_owned(),
            steam_app_id: 570,
            executables: vec!["dota2.exe".to_owned()],
            trigger_bases: vec![TriggerBasis::Gsi],
            supports_event_detection: false,
        },
        GameMeta {
            id: GameId::parse("valorant").expect("内置 id 必须合法"),
            display_name: "无畏契约".to_owned(),
            steam_app_id: 0,
            executables: vec!["valorant.exe".to_owned()],
            trigger_bases: vec![TriggerBasis::ComputerVision],
            supports_event_detection: false,
        },
        GameMeta {
            id: GameId::parse("apex").expect("内置 id 必须合法"),
            display_name: "Apex 英雄".to_owned(),
            steam_app_id: 1172470,
            executables: vec!["r5apex.exe".to_owned(), "r5apex_dx12.exe".to_owned()],
            trigger_bases: vec![TriggerBasis::ComputerVision],
            supports_event_detection: false,
        },
        GameMeta {
            id: GameId::parse("lol").expect("内置 id 必须合法"),
            display_name: "英雄联盟".to_owned(),
            steam_app_id: 0,
            executables: vec!["league of legends.exe".to_owned()],
            trigger_bases: vec![TriggerBasis::OfficialApi],
            supports_event_detection: false,
        },
    ]
}

/// 按 id 查内置元数据。
#[must_use]
pub fn find_builtin(id: &GameId) -> Option<GameMeta> {
    builtin_games().into_iter().find(|meta| &meta.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_id_normalizes_case_and_whitespace() {
        let id = GameId::parse("  CS2 ").expect("应当解析成功");
        assert_eq!(id.as_str(), "cs2");
    }

    #[test]
    fn game_id_rejects_illegal_input() {
        assert!(GameId::parse("").is_none());
        assert!(GameId::parse("counter strike").is_none());
        assert!(GameId::parse("a/b").is_none());
        assert!(GameId::parse(&"x".repeat(64)).is_none());
    }

    #[test]
    fn cs2_meta_matches_process_and_prefers_gsi() {
        let meta = find_builtin(&GameId::parse("cs2").unwrap()).expect("cs2 必须在内置目录");
        assert!(meta.matches_process("CS2.EXE"));
        assert!(!meta.matches_process("csgo.exe"));
        assert_eq!(meta.primary_basis(), Some(TriggerBasis::Gsi));
        assert!(meta.primary_basis().unwrap().is_authoritative());
    }

    #[test]
    fn only_cs2_claims_real_event_detection_for_now() {
        let with_detection: Vec<_> = builtin_games()
            .into_iter()
            .filter(|m| m.supports_event_detection)
            .map(|m| m.id.to_string())
            .collect();
        assert_eq!(with_detection, vec!["cs2".to_string()]);
    }
}
