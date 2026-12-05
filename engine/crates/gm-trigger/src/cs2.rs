//! CS2 GSI 载荷解析与事件差分。
//!
//! # 关键约束
//!
//! * **只认玩家本人**：必须校验 `player.steamid == provider.steamid`。
//!   观战队友视角时，GSI 仍会推 `player.state.round_kills`，但那是被观战者的数据；
//!   不校验就会出现「队友五杀也被录下来」的假高光。
//! * **增量优先**：GSI 既发全量也发增量（`previously` + `added`），两条路径都要能算出
//!   `round_kills` 的跳变量。
//! * **回合内归零**：新回合开始时计数会被清零，此时不能把「5 → 0」当成负增量。

use std::collections::BTreeMap;

use gm_core::{EventKind, EventSource, GameId, GameMeta, Timestamp, TriggerEvent};
use serde::Deserialize;

/// CS2 的回合阶段。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RoundPhase {
    /// 冻结时间。
    Freezetime,
    /// 回合进行中。
    Live,
    /// 回合结算（炸弹爆炸/拆包后的慢镜头）。
    Over,
    /// 未知阶段（GSI 新增字段时向后兼容）。
    #[default]
    #[serde(other)]
    Unknown,
}

impl RoundPhase {
    /// 展示名。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Freezetime => "冻结时间",
            Self::Live => "进行中",
            Self::Over => "回合结束",
            Self::Unknown => "未知",
        }
    }

    /// 是否处于可以产生击杀的阶段。
    #[must_use]
    pub const fn is_combat(self) -> bool {
        matches!(self, Self::Live)
    }
}

/// 玩家状态快照。
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct PlayerSnapshot {
    /// 玩家 SteamID（64 位）。
    #[serde(default)]
    pub steamid: String,
    /// 本回合击杀数。
    #[serde(default)]
    pub round_kills: u32,
    /// 本回合爆头击杀数。
    #[serde(default)]
    pub round_killhs: u32,
    /// 本回合造成伤害。
    #[serde(default)]
    pub round_totaldmg: u32,
    /// 当前生命值。
    #[serde(default)]
    pub health: u32,
    /// 护甲值。
    #[serde(default)]
    pub armor: u32,
    /// 是否已阵亡。
    #[serde(default)]
    pub is_dead: bool,
    /// 当前持有武器名。
    #[serde(default)]
    pub active_weapon: Option<String>,
    /// 队伍（`CT` / `T`）。
    #[serde(default)]
    pub team: Option<String>,
}

/// 一帧 GSI 载荷（已做「全量 + 增量」归一化）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GsiPayload {
    /// GSI 的 provider 段。
    pub provider: ProviderSection,
    /// 玩家状态。
    pub player: PlayerSnapshot,
    /// 回合状态。
    pub round: RoundSection,
    /// 解析时是否发生了增量合并。
    pub is_incremental: bool,
}

/// GSI 的 `provider` 段。
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct ProviderSection {
    /// 游戏名（应为 `Counter-Strike: Global Offensive`）。
    #[serde(default)]
    pub name: String,
    /// 游戏 AppID（CS2 为 730）。
    #[serde(default)]
    pub appid: u32,
    /// 本该次连接的 SteamID。
    #[serde(default)]
    pub steamid: String,
    /// 载荷版本。
    #[serde(default)]
    pub version: u32,
}

/// GSI 的 `round` 段。
///
/// # 字段依据
///
/// CS2 的 `round` 块**只有** `phase` / `win_team` / `bomb` 三个字段
/// （见 cs2.poggu.me 与多个 GSI 库的结构体定义）。
/// 曾有实现假设存在 `phase_started` 之类的回合序号字段——**并不存在**，
/// 依赖它会导致「新回合计数归零」的判断永远不触发。
///
/// 因此回合切换改为从 `phase` 的状态迁移推断：
/// `over` → `freezetime` 即为新回合开始。
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct RoundSection {
    /// 回合阶段。
    #[serde(default = "default_phase")]
    pub phase: RoundPhase,
    /// 获胜方（`CT` / `T`；未结算时为空）。
    #[serde(default)]
    pub win_team: Option<String>,
    /// 炸弹状态（`planted` / `defused` / `exploded` 等）。
    #[serde(default)]
    pub bomb: Option<String>,
}

fn default_phase() -> RoundPhase {
    RoundPhase::Unknown
}

/// CS2 的 GSI 提供者。
///
/// 内部持有「上一帧状态」用于差分。所有方法都对不完整载荷容错：
/// CS2 的 GSI 在某些时机只推 `round` 而不推 `player`，此时不应误判为「击杀归零」。
pub struct Cs2GsiProvider {
    game: GameMeta,
    /// 玩家自己的 SteamID。为空时退化为「锁定首帧 steamid」。
    expected_steamid: Option<String>,
    /// 未显式配置时，从首帧学到的本人 SteamID。
    observed_steamid: Option<String>,
    last: Option<GsiPayload>,
    payloads: u64,
}

impl Cs2GsiProvider {
    /// 构造。`expected_steamid` 可通过注册表/用户设置提供；`None` 表示不校验。
    #[must_use]
    pub fn new(expected_steamid: Option<String>) -> Self {
        let game = gm_core::game::find_builtin(&GameId::parse(GameId::CS2).expect("cs2 id 合法"))
            .expect("cs2 必须在内置目录中");
        Self {
            game,
            expected_steamid: expected_steamid
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
            observed_steamid: None,
            last: None,
            payloads: 0,
        }
    }

    /// 已处理的载荷数量。
    #[must_use]
    pub fn payload_count(&self) -> u64 {
        self.payloads
    }

    /// 清空差分状态（换局、游戏退出时调用）。
    pub fn reset_state(&mut self) {
        self.last = None;
        self.observed_steamid = None;
    }

    /// 解析一帧原始 JSON，并与上一帧差分，产出事件。
    ///
    /// 返回事件列表（可能为空）。解析失败时返回 `Err`，且**不**更新内部状态，
    /// 保证一帧坏数据不会污染后续差分。
    pub fn ingest(&mut self, raw: &str, now: Timestamp) -> Result<Vec<TriggerEvent>, String> {
        let parsed = Self::parse(raw)?;

        // 过滤别的游戏 / 别的玩家的数据
        if parsed.provider.appid != 0 && parsed.provider.appid != 730 {
            return Err(format!(
                "appid={} 不是 CS2（730）",
                parsed.provider.appid
            ));
        }

        // ── 观战过滤：这是「只记录玩家本人操作」的关键
        //
        // 两种情况都要处理：
        // ① 显式配置了 expected_steamid → 严格比对；
        // ② 未配置（例如首次启动还没读到用户 SteamID）→ 退化为
        //    「信任第一帧的 steamid，之后持续比对」。
        //
        // 后者很重要：不这样做的话，用户第一次开游戏时若恰好处于观战视角，
        // 整局都会把队友的高光当成自己的。
        if self.expected_steamid.is_none() {
            if let Some(baseline) = self.observed_steamid.clone() {
                if !parsed.player.steamid.trim().is_empty()
                    && parsed.player.steamid.trim() != baseline
                {
                    self.payloads += 1;
                    self.last = Some(parsed);
                    return Ok(Vec::new());
                }
            } else if !parsed.player.steamid.trim().is_empty() {
                self.observed_steamid = Some(parsed.player.steamid.trim().to_owned());
            }
        }

        if let Some(expected) = &self.expected_steamid {
            let observed = parsed.player.steamid.trim();
            if !observed.is_empty() && observed != expected {
                // 观战队友视角：忽略，但记住这一帧作为基线，避免切回自己时误判
                self.payloads += 1;
                self.last = Some(parsed);
                return Ok(Vec::new());
            }
        }

        let events = match &self.last {
            None => {
                // 首帧只发「已连接」，不推导击杀（否则会把已发生的击杀当成新事件）
                vec![TriggerEvent::new(
                    self.game.id.clone(),
                    EventKind::SourceConnected,
                    now,
                    EventSource::Gsi,
                )
                .with_meta("payload_version", parsed.provider.version)]
            }
            Some(previous) => self.diff(previous, &parsed, now),
        };

        self.payloads += 1;
        self.last = Some(parsed);
        Ok(events)
    }

    /// 解析原始 JSON；兼容全量载荷与带 `previously`/`added` 的增量载荷。
    fn parse(raw: &str) -> Result<GsiPayload, String> {
        let value: serde_json::Value =
            serde_json::from_str(raw).map_err(|e| format!("JSON 解析失败：{e}"))?;

        let object = value
            .as_object()
            .ok_or_else(|| "载荷不是 JSON 对象".to_owned())?;

        // 增量载荷：`previously` 是旧值，`added` 是新值，其余字段是当前全量
        let previous = object.get("previously");
        let added = object.get("added");

        let merged = if previous.is_some() || added.is_some() {
            let mut base = serde_json::Map::new();
            for (key, value) in object {
                if key == "previously" || key == "added" {
                    continue;
                }
                base.insert(key.clone(), value.clone());
            }
            if let Some(added_obj) = added.and_then(|v| v.as_object()) {
                deep_merge(&mut base, added_obj);
            }
            serde_json::Value::Object(base)
        } else {
            value.clone()
        };

        let provider = serde_json::from_value::<ProviderSection>(
            merged.get("provider").cloned().unwrap_or_default(),
        )
        .unwrap_or_default();

        let player = serde_json::from_value::<PlayerSnapshot>(
            merged
                .get("player")
                .and_then(|p| p.get("state"))
                .cloned()
                .unwrap_or_default(),
        )
        .unwrap_or_default();

        // player.steamid 在 player 顶层，不在 state 里
        let player_root_steamid = merged
            .get("player")
            .and_then(|p| p.get("steamid"))
            .and_then(|v| v.as_str())
            .map(str::to_owned);

        let mut player = player;
        if let Some(steamid) = player_root_steamid {
            if player.steamid.is_empty() {
                player.steamid = steamid;
            }
        }
        if let Some(weapon) = merged
            .get("player")
            .and_then(|p| p.get("weapons"))
            .and_then(|w| w.get("weapon_0"))
            .and_then(|w| w.get("name"))
            .and_then(|v| v.as_str())
        {
            player.active_weapon = Some(weapon.to_owned());
        }
        if let Some(team) = merged
            .get("player")
            .and_then(|p| p.get("team"))
            .and_then(|v| v.as_str())
        {
            player.team = Some(team.to_owned());
        }

        let round = serde_json::from_value::<RoundSection>(
            merged.get("round").cloned().unwrap_or_default(),
        )
        .unwrap_or_default();

        Ok(GsiPayload {
            provider,
            player,
            round,
            is_incremental: previous.is_some() || added.is_some(),
        })
    }

    /// 计算两帧之间的事件。
    fn diff(&self, old: &GsiPayload, new: &GsiPayload, now: Timestamp) -> Vec<TriggerEvent> {
        let mut events = Vec::new();
        let game = &self.game.id;

        // ── 回合切换：计数归零是正常现象，不是负增量
        //
        // CS2 的 `round` 块没有回合序号字段，只能从 phase 迁移推断：
        //   phase 从 `over` 回到 `freezetime` / `live` → 上一回合已结算，这是新回合
        //
        // **不能用「计数变小」作判据**：观战切回自己视角时，round_kills
        // 会从被观战者的人数掉回自己的，那是视角切换而非新回合。
        // 早期版本曾把它当判据，结果切回本人时凭空报出 2 次击杀。
        let new_round = old.round.phase == RoundPhase::Over
            && matches!(new.round.phase, RoundPhase::Freezetime | RoundPhase::Live);

        let kills_delta = if new_round {
            new.player.round_kills
        } else {
            new.player.round_kills.saturating_sub(old.player.round_kills)
        };
        let hs_delta = if new_round {
            new.player.round_killhs
        } else {
            new.player
                .round_killhs
                .saturating_sub(old.player.round_killhs)
        };

        // ── 击杀：一次增量可能跳多个人头（GSI 节流导致合并推送）
        if kills_delta > 0 {
            // 累计本回合连杀数用于多杀判定。
            // 回合切换时 round_kills 已被清空，新回合的增量本身就等于当前值。
            let total = new.player.round_kills;
            for _ in 0..kills_delta {
                events.push(
                    TriggerEvent::new(game.clone(), EventKind::Kill, now, EventSource::Gsi)
                        .with_meta("round_kills", total)
                        .with_meta("round_phase", new.round.phase.label()),
                );
            }
            // 连杀里程碑：2/3/4/5 杀各推一次
            if let Some(milestone) = multikill_milestone(total) {
                events.push(
                    TriggerEvent::new(
                        game.clone(),
                        EventKind::Multikill { count: milestone },
                        now,
                        EventSource::Gsi,
                    )
                    .with_meta("round_kills", total),
                );
            }
        }

        // ── 爆头：与击杀分开计数，因为「一枪两杀」时爆头数可能少于击杀数
        if hs_delta > 0 {
            for _ in 0..hs_delta {
                events.push(
                    TriggerEvent::new(game.clone(), EventKind::Headshot, now, EventSource::Gsi)
                        .with_meta("round_killhs", new.player.round_killhs),
                );
            }
        }

        // ── 阵亡
        if new.player.is_dead && !old.player.is_dead {
            events.push(
                TriggerEvent::new(game.clone(), EventKind::Death, now, EventSource::Gsi)
                    .with_meta("health", new.player.health),
            );
        }

        // ── 炸弹：只在状态文本变化时推，避免每帧刷屏
        if old.round.bomb != new.round.bomb {
            if let Some(bomb) = new.round.bomb.as_deref() {
                let kind = match bomb {
                    "planted" => Some(EventKind::ObjectivePlanted),
                    "defused" => Some(EventKind::ObjectiveDefused),
                    "exploded" => Some(EventKind::ObjectiveExploded),
                    _ => None,
                };
                if let Some(kind) = kind {
                    events.push(
                        TriggerEvent::new(game.clone(), kind, now, EventSource::Gsi)
                            .with_meta("bomb", bomb),
                    );
                }
            }
        }

        // ── 回合结算
        if old.round.phase != RoundPhase::Over && new.round.phase == RoundPhase::Over {
            if let Some(winner) = new.round.win_team.as_deref() {
                let mine = new.player.team.as_deref().unwrap_or("");
                let kind = if winner.eq_ignore_ascii_case(mine) {
                    EventKind::RoundWin
                } else {
                    EventKind::RoundLoss
                };
                events.push(
                    TriggerEvent::new(game.clone(), kind, now, EventSource::Gsi)
                        .with_meta("win_team", winner)
                        .with_meta("my_team", mine),
                );
            }
        }

        events
    }
}

/// 连杀里程碑：2/3/4/5 才值得单独播报，1 不算多杀。
fn multikill_milestone(total_kills: u32) -> Option<u32> {
    match total_kills {
        2..=5 => Some(total_kills),
        n if n > 5 => Some(5), // 超过 5 仍报 ACE
        _ => None,
    }
}

/// 递归合并两个 JSON 对象（`added` 覆盖到 `base` 上）。
fn deep_merge(base: &mut serde_json::Map<String, serde_json::Value>, added: &serde_json::Map<String, serde_json::Value>) {
    for (key, value) in added {
        match (base.get_mut(key), value) {
            (Some(serde_json::Value::Object(existing)), serde_json::Value::Object(incoming)) => {
                deep_merge(existing, incoming);
            }
            _ => {
                base.insert(key.clone(), value.clone());
            }
        }
    }
}

/// 从载荷里提取的调试摘要，用于界面显示「当前在打什么」。
#[must_use]
pub fn summarize(payload: &GsiPayload) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    map.insert("阶段".to_owned(), payload.round.phase.label().to_owned());
    map.insert("本回合击杀".to_owned(), payload.player.round_kills.to_string());
    map.insert(
        "本回合爆头".to_owned(),
        payload.player.round_killhs.to_string(),
    );
    map.insert("生命".to_owned(), payload.player.health.to_string());
    if let Some(team) = &payload.player.team {
        map.insert("队伍".to_owned(), team.clone());
    }
    if let Some(weapon) = &payload.player.active_weapon {
        map.insert("武器".to_owned(), weapon.clone());
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: &str = "76561198000000001";
    const TEAMMATE: &str = "76561198000000002";

    /// 构造贴近真实 CS2 GSI 的载荷。
    ///
    /// 注意 `round` 块只有 phase / win_team / bomb —— **没有回合序号字段**。
    /// 早期版本用了自造的 `phase_started`，测试全绿但真实游戏里根本不存在，
    /// 导致「新回合计数归零」的判断永远不触发。这里刻意按真实协议构造。
    fn frame(steamid: &str, kills: u32, hs: u32, phase: &str) -> String {
        format!(
            r#"{{
              "provider": {{ "name": "Counter-Strike: Global Offensive", "appid": 730, "version": 5, "steamid": "{steamid}" }},
              "map": {{ "mode": "competitive", "name": "de_mirage", "phase": "{phase}" }},
              "player": {{
                "steamid": "{steamid}",
                "team": "CT",
                "state": {{ "health": 100, "armor": 100, "round_kills": {kills}, "round_killhs": {hs}, "round_totaldmg": 0, "is_dead": false }}
              }},
              "round": {{ "phase": "{phase}" }}
            }}"#
        )
    }

    fn provider() -> Cs2GsiProvider {
        Cs2GsiProvider::new(Some(ME.to_owned()))
    }

    #[test]
    fn first_payload_only_reports_connection() {
        let mut p = provider();
        let events = p.ingest(&frame(ME, 0, 0, "live"), Timestamp::from_secs(1)).expect("应当解析成功");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, EventKind::SourceConnected);
        assert!(!events.iter().any(|e| e.event_type == EventKind::Kill));
    }

    #[test]
    fn kill_increment_produces_kill_event() {
        let mut p = provider();
        p.ingest(&frame(ME, 0, 0, "live"), Timestamp::from_secs(1)).unwrap();
        let events = p.ingest(&frame(ME, 1, 1, "live"), Timestamp::from_secs(2)).unwrap();

        let kinds: Vec<_> = events.iter().map(|e| e.event_type.clone()).collect();
        assert!(kinds.contains(&EventKind::Kill), "应有击杀，实际 {kinds:?}");
        assert!(kinds.contains(&EventKind::Headshot), "应有爆头，实际 {kinds:?}");
    }

    #[test]
    fn spectator_teammate_kills_are_filtered_out() {
        let mut p = provider();
        p.ingest(&frame(ME, 0, 0, "live"), Timestamp::from_secs(1)).unwrap();
        // 观战队友：kills 从 0 涨到 3，但 steamid 是队友
        let events = p
            .ingest(&frame(TEAMMATE, 3, 3, "live"), Timestamp::from_secs(2))
            .unwrap();
        assert!(
            events.is_empty(),
            "观战队友的击杀不应产生事件，实际 {events:?}"
        );
    }

    #[test]
    fn switching_back_from_spectating_does_not_fake_kills() {
        let mut p = provider();
        p.ingest(&frame(ME, 0, 0, "live"), Timestamp::from_secs(1)).unwrap();
        // 观战队友 3 杀（被过滤，但作为新基线）
        p.ingest(&frame(TEAMMATE, 3, 3, "live"), Timestamp::from_secs(2))
            .unwrap();
        // 切回自己：kills 仍是 2，相对队友的 3 是「负增量」，不应报击杀
        let events = p.ingest(&frame(ME, 2, 1, "live"), Timestamp::from_secs(3)).unwrap();
        assert!(
            !events.iter().any(|e| e.event_type == EventKind::Kill),
            "切回自己时不应凭空产生击杀，实际 {events:?}"
        );
    }

    #[test]
    fn multikill_milestones_fire_once_per_threshold() {
        let mut p = provider();
        p.ingest(&frame(ME, 0, 0, "live"), Timestamp::from_secs(1)).unwrap();

        let mut milestones = Vec::new();
        for total in 1..=5u32 {
            let events = p
                .ingest(&frame(ME, total, 0, "live"), Timestamp::from_secs(1 + u64::from(total)))
                .unwrap();
            for event in events {
                if let EventKind::Multikill { count } = event.event_type {
                    milestones.push(count);
                }
            }
        }
        assert_eq!(milestones, vec![2, 3, 4, 5], "应依次报双杀/三杀/四杀/五杀");
    }

    #[test]
    fn new_round_zeroing_does_not_emit_negative_or_fake_kills() {
        let mut p = provider();
        p.ingest(&frame(ME, 0, 0, "live"), Timestamp::from_secs(1)).unwrap();
        p.ingest(&frame(ME, 3, 2, "live"), Timestamp::from_secs(2)).unwrap();
        // 新回合，计数归零
        let events = p.ingest(&frame(ME, 0, 0, "freezetime"), Timestamp::from_secs(60)).unwrap();
        assert!(!events.iter().any(|e| e.event_type == EventKind::Kill));
    }

    #[test]
    fn round_over_to_freezetime_starts_new_round() {
        // 回归：早期用自造的 `round.phase_started` 判断回合切换，
        // 而 CS2 的 round 块根本没有这个字段，导致判断永远失败。
        // 现在改为从 phase 迁移推断：over → freezetime 即新回合。
        let mut p = provider();
        p.ingest(&frame(ME, 2, 1, "live"), Timestamp::from_secs(1)).unwrap();
        p.ingest(&frame(ME, 2, 1, "over"), Timestamp::from_secs(2)).unwrap();

        let events = p
            .ingest(&frame(ME, 1, 0, "freezetime"), Timestamp::from_secs(60))
            .unwrap();
        let kills = events.iter().filter(|e| e.event_type == EventKind::Kill).count();
        assert_eq!(kills, 1, "新回合首杀应报 1 次，实际 {kills} 次；事件：{events:?}");
    }

    #[test]
    fn kills_decreasing_without_phase_change_is_not_a_new_round() {
        // 计数回落**不能**当作新回合判据：观战切回自己视角时，
        // round_kills 会从被观战者的人数掉回自己的，那是视角切换。
        // 早期版本误把它当判据，导致切回本人时凭空报出击杀。
        let mut p = provider();
        p.ingest(&frame(ME, 0, 0, "live"), Timestamp::from_secs(1)).unwrap();
        p.ingest(&frame(ME, 3, 2, "live"), Timestamp::from_secs(2)).unwrap();

        // phase 仍是 live，kills 从 3 掉到 1 —— 不能报击杀
        let events = p.ingest(&frame(ME, 1, 0, "live"), Timestamp::from_secs(3)).unwrap();
        let kills = events.iter().filter(|e| e.event_type == EventKind::Kill).count();
        assert_eq!(
            kills, 0,
            "计数回落不等于新回合（可能是视角切换），不应报击杀；实际 {kills} 次"
        );
    }

    #[test]
    fn round_block_matches_real_cs2_schema() {
        // 协议契约测试：确保测试数据不再携带真实 CS2 没有的字段
        let json = frame(ME, 1, 0, "live");
        let parsed: serde_json::Value = serde_json::from_str(&json).expect("JSON 合法");
        let round = parsed.get("round").expect("应有 round 块");
        assert!(
            round.get("phase_started").is_none(),
            "真实 CS2 round 块没有 phase_started 字段"
        );
        assert!(round.get("phase").is_some(), "round.phase 必须存在");
    }

    #[test]
    fn round_over_emits_win_or_loss_by_team() {
        let mut p = provider();
        p.ingest(&frame(ME, 0, 0, "live"), Timestamp::from_secs(1)).unwrap();

        let win = format!(
            r#"{{"provider":{{"appid":730}},"player":{{"steamid":"{ME}","team":"CT","state":{{"round_kills":1,"round_killhs":0}}}},"round":{{"phase":"over","win_team":"CT"}}}}"#
        );
        let events = p.ingest(&win, Timestamp::from_secs(100)).unwrap();
        assert!(events.iter().any(|e| e.event_type == EventKind::RoundWin));

        p.reset_state();
        p.ingest(&frame(ME, 0, 0, "live"), Timestamp::from_secs(200)).unwrap();
        let loss = format!(
            r#"{{"provider":{{"appid":730}},"player":{{"steamid":"{ME}","team":"CT","state":{{"round_kills":0,"round_killhs":0}}}},"round":{{"phase":"over","win_team":"T"}}}}"#
        );
        let events = p.ingest(&loss, Timestamp::from_secs(300)).unwrap();
        assert!(events.iter().any(|e| e.event_type == EventKind::RoundLoss));
    }

    #[test]
    fn bomb_state_changes_emit_objective_events() {
        let mut p = provider();
        p.ingest(&frame(ME, 0, 0, "live"), Timestamp::from_secs(1)).unwrap();
        let planted = format!(
            r#"{{"provider":{{"appid":730}},"player":{{"steamid":"{ME}","team":"T","state":{{"round_kills":0}}}},"round":{{"phase":"live","bomb":"planted"}}}}"#
        );
        let events = p.ingest(&planted, Timestamp::from_secs(50)).unwrap();
        assert!(events.iter().any(|e| e.event_type == EventKind::ObjectivePlanted));
    }

    #[test]
    fn incremental_payload_with_added_block_is_merged() {
        let mut p = provider();
        p.ingest(&frame(ME, 0, 0, "live"), Timestamp::from_secs(1)).unwrap();
        // 典型增量：只带 added 里的变化
        let incremental = format!(
            r#"{{"player":{{"steamid":"{ME}","team":"CT","state":{{"round_kills":1,"round_killhs":1}}}},"added":{{"player":{{"state":{{"round_kills":1,"round_killhs":1}}}}}}}}"#
        );
        let events = p.ingest(&incremental, Timestamp::from_secs(2)).unwrap();
        assert!(
            events.iter().any(|e| e.event_type == EventKind::Kill),
            "增量载荷应能解析出击杀，实际 {events:?}"
        );
    }

    #[test]
    fn auto_locks_first_steamid_and_filters_then_spectating() {
        // 回归：未显式配置 steamid 时（gm serve 的默认路径），
        // 观战队友的连杀曾被误当成自己的高光。
        let mut p = Cs2GsiProvider::new(None);
        p.ingest(&frame(ME, 0, 0, "live"), Timestamp::from_secs(1))
            .unwrap();

        // 队友五杀：必须被过滤
        let events = p
            .ingest(&frame(TEAMMATE, 5, 5, "live"), Timestamp::from_secs(2))
            .unwrap();
        assert!(
            events.is_empty(),
            "自动锁定首帧 steamid 后，队友击杀不应产生事件，实际 {events:?}"
        );

        // 切回本人：count 从队友的 5 回落到 2，属于「视角切换」而非击杀，不得误报
        let events = p
            .ingest(&frame(ME, 2, 1, "live"), Timestamp::from_secs(3))
            .unwrap();
        assert!(
            !events.iter().any(|e| e.event_type == EventKind::Kill),
            "切回本人时不得凭空产生击杀，实际 {events:?}"
        );

        // 切回之后本人的真实击杀仍然要能被识别
        let events = p
            .ingest(&frame(ME, 3, 2, "live"), Timestamp::from_secs(4))
            .unwrap();
        assert!(
            events.iter().any(|e| e.event_type == EventKind::Kill),
            "切回本人后的真实击杀应被识别，实际 {events:?}"
        );
    }

    #[test]
    fn reset_clears_learned_steamid() {
        let mut p = Cs2GsiProvider::new(None);
        p.ingest(&frame(ME, 0, 0, "live"), Timestamp::from_secs(1))
            .unwrap();
        p.reset_state();
        // 重置后可以重新学习（例如换了账号/换了机器）
        p.ingest(&frame(TEAMMATE, 0, 0, "live"), Timestamp::from_secs(2))
            .unwrap();
        let events = p
            .ingest(&frame(TEAMMATE, 1, 0, "live"), Timestamp::from_secs(3))
            .unwrap();
        assert!(events.iter().any(|e| e.event_type == EventKind::Kill));
    }

    #[test]
    fn wrong_appid_is_rejected() {
        let mut p = provider();
        let dota = format!(
            r#"{{"provider":{{"appid":570}},"player":{{"steamid":"{ME}","state":{{"round_kills":99}}}},"round":{{"phase":"live"}}}}"#
        );
        let err = p.ingest(&dota, Timestamp::from_secs(1)).unwrap_err();
        assert!(err.contains("570"));
        assert_eq!(p.payload_count(), 0, "被拒绝的载荷不应计数");
    }

    #[test]
    fn malformed_json_does_not_corrupt_state() {
        let mut p = provider();
        p.ingest(&frame(ME, 0, 0, "live"), Timestamp::from_secs(1)).unwrap();
        assert!(p.ingest("{not json", Timestamp::from_secs(2)).is_err());
        // 状态未被污染：下一帧 kills=1 仍能被识别
        let events = p.ingest(&frame(ME, 1, 0, "live"), Timestamp::from_secs(3)).unwrap();
        assert!(events.iter().any(|e| e.event_type == EventKind::Kill));
    }

    #[test]
    fn summarize_reports_readable_state() {
        let mut p = provider();
        p.ingest(&frame(ME, 2, 1, "live"), Timestamp::from_secs(1)).unwrap();
        let payload = GsiPayload::parse_for_test(&frame(ME, 2, 1, "live"));
        let summary = summarize(&payload);
        assert_eq!(summary.get("本回合击杀").map(String::as_str), Some("2"));
        assert_eq!(summary.get("阶段").map(String::as_str), Some("进行中"));
    }

    impl GsiPayload {
        fn parse_for_test(raw: &str) -> Self {
            Cs2GsiProvider::parse(raw).expect("解析应当成功")
        }
    }
}
