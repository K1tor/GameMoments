//! CS2 Game State Integration 配置文件生成与安装。
//!
//! CS2 读取 `game/csgo/cfg/gamestate_integration_*.cfg`（KeyValues 文本格式），
//! 按其中声明的 `uri` 把比赛状态以 HTTP POST 推到本地端口。
//!
//! # 我们要什么、不要什么
//!
//! 只要「玩家本人状态 + 回合状态」这两小块，**不订阅** `map`、`allplayers`、
//! `bomb` 这类会显著增加推送体积与频率的块——反作弊软件对异常的远距离开销更敏感，
//! 我们也确实用不到队友坐标。
//!
//! # 认证
//!
//! 支持 `auth.token`，服务端会校验 `Authorization: Bearer <token>`。
//! 若配置里留空，则退化为「仅接受本机回环地址」的弱校验（见 `gsi_server`）。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use gm_core::{EngineError, EngineResult};

/// 文件名前缀；CS2 只认 `gamestate_integration_` 开头的 `.cfg`。
pub const CFG_PREFIX: &str = "gamestate_integration_";

/// 建议使用的配置文件名。
pub const DEFAULT_CFG_NAME: &str = "gamestate_integration_autoclip.cfg";

/// GSI 认证令牌。
///
/// 只接受 `[A-Za-z0-9_-]`，长度 8..=64；空令牌表示不启用认证。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct GsiAuthToken(String);

impl GsiAuthToken {
    /// 校验并构造；返回 `None` 表示非法。
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if !(8..=64).contains(&trimmed.len()) {
            return None;
        }
        if !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return None;
        }
        Some(Self(trimmed.to_owned()))
    }

    /// 生成一个确定性的伪随机令牌（基于系统时间与进程 id，不引入 rand 依赖）。
    ///
    /// 目的只是防止其他本机程序顺手往端口里灌数据，不是密码学令牌。
    #[must_use]
    pub fn generate() -> Self {
        use std::time::{SystemTime, UNIX_EPOCH};
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let pid = u128::from(std::process::id());
        let mixed = nanos
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .wrapping_add(pid.wrapping_mul(0xBF58_476D_1CE4_E5B9));
        let token = format!("gm{:016x}", mixed as u64);
        Self(token)
    }

    /// 取出字符串。
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// GSI 订阅配置。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GsiConfig {
    /// 配置在游戏内的显示名（CS2 会显示成 "GameMoments"）。
    pub name: String,
    /// 推送地址，形如 `http://127.0.0.1:48123/`。
    pub uri: String,
    /// 认证令牌；空表示不启用 Bearer 校验。
    pub auth_token: Option<GsiAuthToken>,
    /// 推送超时（毫秒）：CS2 在多少毫秒内没收到 2xx 就判为失败。
    pub timeout_ms: u32,
    /// 事件合并窗口（秒）。
    ///
    /// **不是「缓存多久」**，而是「把这段时间内发生的多个事件合并成一次请求」。
    /// 设大 → 网络请求少，但事件会延迟推送，时间轴整体错位。
    /// 高光场景必须保持很小（0.1）。
    pub buffer_seconds: f64,
    /// 推送节流（秒）：两次请求之间的最小间隔，0 表示不限。
    pub throttle_seconds: f64,
    /// 是否订阅玩家本人的状态块。
    pub include_player: bool,
    /// 是否订阅回合状态块。
    pub include_round: bool,
    /// 是否订阅地图状态块（默认关闭，减小体积）。
    pub include_map: bool,
}

impl GsiConfig {
    /// 生成本机默认配置。
    ///
    /// # 参数取值的依据
    ///
    /// | 字段 | 值 | 为什么 |
    /// | --- | --- | --- |
    /// | `timeout` | 1.0s | 服务端必须在 1 秒内回 2xx，否则 CS2 认为超时。本服务只把 body 入队就返回，远快于此 |
    /// | `buffer` | **0.1s** | 把这段时间内的事件**合并**成一次请求。设大会让事件延迟推送，高光时间轴整体错位——这是曾经踩过的坑 |
    /// | `throttle` | 0.1s | 限制发送频率上限，即最多 10 次/秒。足够捕捉击杀，又不会刷爆 |
    /// | `heartbeat` | 10s | 无变化时的保活间隔，兼作「事件源是否连通」的探测 |
    ///
    /// 这些取值与项目里已实测通过的 .NET 版保持一致，避免两套实现行为不同。
    #[must_use]
    pub fn local(port: u16, token: Option<GsiAuthToken>) -> Self {
        Self {
            name: "GameMoments".to_owned(),
            uri: format!("http://127.0.0.1:{port}/"),
            auth_token: token,
            timeout_ms: 1000,
            // 关键：不是「缓存 5 秒」，而是「最多合并 0.1 秒内的事件」
            buffer_seconds: 0.1,
            throttle_seconds: 0.1,
            include_player: true,
            include_round: true,
            // 解析器要用 map 块判断比赛是否在进行、确认对局上下文
            include_map: true,
        }
    }

    /// 校验字段合法性。
    pub fn validate(&self) -> EngineResult<()> {
        if !self.uri.starts_with("http://127.0.0.1:") && !self.uri.starts_with("http://localhost:") {
            return Err(EngineError::Config(format!(
                "GSI uri 必须指向本机回环地址，当前为 {}",
                self.uri
            )));
        }
        if !(100..=10_000).contains(&self.timeout_ms) {
            return Err(EngineError::Config(format!(
                "GSI timeout 应在 100..=10000 毫秒，当前 {}",
                self.timeout_ms
            )));
        }
        if self.throttle_seconds < 0.0 || self.throttle_seconds > 10.0 {
            return Err(EngineError::Config(format!(
                "GSI throttle 应在 0..=10 秒，当前 {}",
                self.throttle_seconds
            )));
        }
        Ok(())
    }

    /// 渲染成 CS2 可读的 KeyValues 文本。
    ///
    /// 注意：CS2 的解析器对缩进不敏感，但对双引号与转义敏感；
    /// 这里只输出 ASCII 安全字符，避免因编码问题整份配置被忽略。
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = String::with_capacity(512);
        out.push_str("\"GameMoments Integration\"\n{\n");
        out.push_str(&format!("    \"uri\"           \"{}\"\n", self.uri));
        out.push_str(&format!(
            "    \"timeout\"       \"{:.2}\"\n",
            f64::from(self.timeout_ms) / 1000.0
        ));
        out.push_str(&format!("    \"buffer\"        \"{:.2}\"\n", self.buffer_seconds));
        out.push_str(&format!(
            "    \"throttle\"      \"{:.2}\"\n",
            self.throttle_seconds
        ));
        out.push_str(&format!("    \"heartbeat\"     \"{:.2}\"\n", 10.0));

        // auth 与 data 同级，不在 data 里面。
        // 依据：实测运行的 SteelSeries / PWA 配置都是这个层级；
        // 放进 data 会导致 CS2 读不到 token，Bearer 校验永远失败。
        if let Some(token) = &self.auth_token {
            out.push_str("    \"auth\"\n    {\n");
            out.push_str(&format!("        \"token\" \"{}\"\n", token.as_str()));
            out.push_str("    }\n");
        }

        out.push_str("    \"data\"\n    {\n");

        if self.include_player {
            out.push_str("        \"player_id\"            \"1\"\n");
            out.push_str("        \"player_state\"         \"1\"\n");
            out.push_str("        \"player_weapons\"       \"0\"\n");
            out.push_str("        \"player_match_stats\"   \"1\"\n");
        }
        if self.include_round {
            out.push_str("        \"round\"                \"1\"\n");
        }
        if self.include_map {
            out.push_str("        \"map\"                  \"1\"\n");
        }
        // provider 段用于确认 appid 与 steamid，是过滤观战视角的关键
        out.push_str("        \"provider\"             \"1\"\n");
        out.push_str("    }\n");
        out.push_str("}\n");
        out
    }
}

/// Steam 安装路径探测结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SteamPaths {
    /// Steam 根目录，例如 `C:\Program Files (x86)\Steam`。
    pub steam_root: PathBuf,
    /// 库目录列表（`steamapps` 所在目录）。
    pub libraries: Vec<PathBuf>,
    /// 找到的 CS2 `cfg` 目录。
    pub cs2_cfg_dir: Option<PathBuf>,
}

impl SteamPaths {
    /// 从注册表候选与常见路径推断 Steam 位置，并解析 `libraryfolders.vdf`。
    ///
    /// 纯文件系统探测，不写注册表、不需要管理员权限。
    #[must_use]
    pub fn detect() -> Option<Self> {
        let root = Self::find_steam_root()?;
        let libraries = Self::parse_library_folders(&root);
        let cs2_cfg_dir = Self::find_cs2_cfg(&libraries);
        Some(Self {
            steam_root: root,
            libraries,
            cs2_cfg_dir,
        })
    }

    /// 按优先级探测 Steam 根目录。
    fn find_steam_root() -> Option<PathBuf> {
        let mut candidates: Vec<PathBuf> = Vec::new();

        for var in ["ProgramFiles(x86)", "ProgramFiles", "ProgramW6432"] {
            if let Ok(base) = std::env::var(var) {
                candidates.push(Path::new(&base).join("Steam"));
            }
        }
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            candidates.push(Path::new(&local).join("Steam"));
        }
        // 盘符兜底：很多机器把 Steam 装在非系统盘
        for drive in ['C', 'D', 'E', 'F', 'G'] {
            candidates.push(PathBuf::from(format!("{drive}:\\Steam")));
            candidates.push(PathBuf::from(format!("{drive}:\\Program Files (x86)\\Steam")));
        }

        candidates
            .into_iter()
            .find(|p| p.join("steamapps").is_dir() || p.join("Steam.exe").is_file())
    }

    /// 解析 `steamapps/libraryfolders.vdf`，抓出所有库目录。
    ///
    /// 不引入完整 VDF 解析器：只需要 `"path"` 的值，用行扫描足够且更抗格式变化。
    #[must_use]
    pub fn parse_library_folders(steam_root: &Path) -> Vec<PathBuf> {
        let mut libraries = vec![steam_root.to_path_buf()];
        let vdf = steam_root.join("steamapps").join("libraryfolders.vdf");
        let Ok(text) = std::fs::read_to_string(&vdf) else {
            return libraries;
        };

        for line in text.lines() {
            let trimmed = line.trim();
            let lower = trimmed.to_ascii_lowercase();
            if !lower.starts_with("\"path\"") {
                continue;
            }
            if let Some(value) = Self::last_quoted(trimmed) {
                let path = PathBuf::from(value.replace("\\\\", "\\"));
                if path.is_dir() && !libraries.contains(&path) {
                    libraries.push(path);
                }
            }
        }
        libraries
    }

    /// 取一行里最后一个双引号包裹的值。
    fn last_quoted(line: &str) -> Option<&str> {
        // 形如：  "path"    "D:\\SteamLibrary"
        // split 后依次是 "", "path", "  ", "D:\\SteamLibrary", ""
        // 奇数索引即引号内的值，取最后一个非空者。
        let mut last = None;
        for (index, part) in line.split('"').enumerate() {
            if index % 2 == 1 {
                last = Some(part);
            }
        }
        last.filter(|s| !s.is_empty())
    }

    /// 在所有库里找 CS2 的 cfg 目录。
    #[must_use]
    pub fn find_cs2_cfg(libraries: &[PathBuf]) -> Option<PathBuf> {
        // 不同版本/不同来源的 CS2 目录名略有差异，逐个尝试
        const RELATIVE: [&str; 3] = [
            "steamapps\\common\\Counter-Strike Global Offensive\\game\\csgo\\cfg",
            "steamapps/common/Counter-Strike Global Offensive/game/csgo/cfg",
            "steamapps\\common\\Counter-Strike Global Offensive\\csgo\\cfg",
        ];
        for lib in libraries {
            for rel in RELATIVE {
                let candidate = lib.join(rel);
                if candidate.is_dir() {
                    return Some(candidate);
                }
            }
        }
        None
    }

    /// 目标配置文件的完整路径。
    #[must_use]
    pub fn cfg_path(&self, file_name: &str) -> Option<PathBuf> {
        self.cs2_cfg_dir.as_ref().map(|dir| dir.join(file_name))
    }
}

/// 安装/卸载 GSI 配置。
pub struct GsiConfigInstaller;

impl GsiConfigInstaller {
    /// 把配置写入 CS2 的 cfg 目录，返回写入路径。
    ///
    /// 已存在同名文件时先备份为 `<name>.bak`，避免覆盖用户手写的配置。
    ///
    /// # 为什么必须写 UTF-8 无 BOM
    ///
    /// Valve 官方文档明确警告：
    /// > Make sure the configuration-file has no UTF8-BOM,
    /// > or else the configuration-file won't load.
    ///
    /// 带 BOM 的文件会被 CS2 **静默忽略**——不会报错，只是永远收不到数据。
    /// 这是最难排查的一类问题，因此这里显式断言并去掉可能的 BOM。
    pub fn install(config: &GsiConfig, cfg_dir: &Path, file_name: &str) -> EngineResult<PathBuf> {
        config.validate()?;

        if !file_name.starts_with(CFG_PREFIX) || !file_name.ends_with(".cfg") {
            return Err(EngineError::Config(format!(
                "GSI 配置文件名必须以 {CFG_PREFIX} 开头且以 .cfg 结尾，当前 {file_name}"
            )));
        }

        if !cfg_dir.is_dir() {
            return Err(EngineError::GameInstallMissing(format!(
                "cfg 目录不存在：{}",
                cfg_dir.display()
            )));
        }

        let target = cfg_dir.join(file_name);
        if target.is_file() {
            let backup = cfg_dir.join(format!("{file_name}.bak"));
            std::fs::copy(&target, &backup).map_err(|err| EngineError::GsiConfigWrite {
                path: backup.display().to_string(),
                message: err.to_string(),
            })?;
        }

        // 无 BOM 写入：render() 产出纯 ASCII，这里再兜底剥一次 BOM，
        // 防止将来有人改了 render 引入非 ASCII 前缀。
        let mut content = config.render();
        if let Some(stripped) = content.strip_prefix('\u{feff}') {
            content = stripped.to_owned();
        }

        std::fs::write(&target, content).map_err(|err| EngineError::GsiConfigWrite {
            path: target.display().to_string(),
            message: err.to_string(),
        })?;

        Ok(target)
    }

    /// 移除我们写入的配置（用户卸载时调用）。不存在时视为成功。
    pub fn uninstall(cfg_dir: &Path, file_name: &str) -> EngineResult<bool> {
        let target = cfg_dir.join(file_name);
        if !target.exists() {
            return Ok(false);
        }
        std::fs::remove_file(&target)?;
        Ok(true)
    }

    /// 判断我们的配置是否已经就位。
    #[must_use]
    pub fn is_installed(cfg_dir: &Path, file_name: &str) -> bool {
        cfg_dir.join(file_name).is_file()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rendered_config_is_valid_keyvalues() {
        let cfg = GsiConfig::local(48123, None);
        let text = cfg.render();
        assert!(text.contains("\"uri\""));
        assert!(text.contains("http://127.0.0.1:48123/"));
        // 花括号必须配平
        assert_eq!(text.matches('{').count(), text.matches('}').count());
        // 每行引号必须成对
        for line in text.lines().filter(|l| l.contains('"')) {
            assert_eq!(line.matches('"').count() % 2, 0, "引号未配对：{line}");
        }
    }

    #[test]
    fn rendered_config_includes_auth_when_token_present() {
        let token = GsiAuthToken::parse("gm0123456789abcdef").expect("合法 token");
        let cfg = GsiConfig::local(48123, Some(token));
        let text = cfg.render();
        assert!(text.contains("\"auth\""));
        assert!(text.contains("gm0123456789abcdef"));
    }

    #[test]
    fn map_block_is_enabled_by_default() {
        // map 块默认开启：解析器要它判断比赛阶段与对局上下文。
        // 曾经默认关闭，但那样 round/map.phase 的信息会缺失。
        let mut cfg = GsiConfig::local(48123, None);
        assert!(cfg.render().contains("\"map\""), "map 应默认开启");

        // 仍然可以显式关掉（减小载荷体积）
        cfg.include_map = false;
        assert!(!cfg.render().contains("\"map\""));
    }

    #[test]
    fn buffer_keeps_events_near_realtime() {
        // 回归：buffer 是「事件合并窗口」，不是「缓存时长」。
        // 设成 5 秒会让事件延迟 5 秒推送，高光时间轴整体错位。
        let cfg = GsiConfig::local(48123, None);
        assert!(
            cfg.buffer_seconds <= 0.2,
            "buffer 必须很小以保证事件实时性，当前 {}",
            cfg.buffer_seconds
        );
        assert!(cfg.render().contains("\"buffer\"        \"0.10\""), "渲染值应为 0.10");
    }

    #[test]
    fn render_has_no_bom_and_is_pure_ascii() {
        // Valve 官方文档：配置带 UTF-8 BOM 会被 CS2 静默忽略。
        // 这是最难排查的问题（不报错、只是收不到数据），因此必须钉死。
        let cfg = GsiConfig::local(48123, None);
        let text = cfg.render();

        assert!(
            text.as_bytes().first() == Some(&b'"'),
            "文件首字节必须是双引号，不能是 BOM"
        );
        assert!(!text.starts_with('\u{feff}'), "不能以 BOM 开头");
        assert!(
            text.is_ascii(),
            "配置内容必须是纯 ASCII（非 ASCII 内容可能引入 BOM 或编码问题）"
        );
    }

    #[test]
    fn install_writes_file_without_bom() {
        let dir = std::env::temp_dir().join(format!("gm-bom-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建目录");

        let cfg = GsiConfig::local(48123, None);
        let path = GsiConfigInstaller::install(&cfg, &dir, DEFAULT_CFG_NAME).expect("安装成功");

        let bytes = std::fs::read(&path).expect("读文件");
        assert_ne!(
            bytes.get(..3),
            Some(&[0xEF, 0xBB, 0xBF][..]),
            "落盘文件不能带 UTF-8 BOM（0xEF 0xBB 0xBF）"
        );
        assert_eq!(bytes.first(), Some(&b'"'), "首字节应为双引号");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn auth_is_sibling_of_data_not_nested_inside() {
        // 回归：auth 必须在顶层与 data 同级。
        // 曾经误放进 data 里，CS2 读不到 token，Bearer 校验永远失败。
        // 依据：SteelSeries 与 PWA 的实测运行配置都是这个层级。
        let token = GsiAuthToken::parse("gm0123456789abcdef").expect("合法 token");
        let cfg = GsiConfig::local(48123, Some(token));
        let text = cfg.render();

        let auth_pos = text.find("\"auth\"").expect("应含 auth");
        let data_pos = text.find("\"data\"").expect("应含 data");

        assert!(auth_pos < data_pos, "auth 必须在 data 之前出现（同级）");

        // auth 块的缩进是 4 空格（顶层），不是 8 空格（嵌在 data 里）
        let auth_line = text
            .lines()
            .find(|l| l.trim_start().starts_with("\"auth\""))
            .expect("应有 auth 行");
        let indent = auth_line.len() - auth_line.trim_start().len();
        assert_eq!(indent, 4, "auth 应缩进 4 空格（与 data 同级），实际 {indent}");
    }

    #[test]
    fn config_does_not_include_unverified_fields() {
        // phase_countdowns 未在实测配置中出现过，不确定 CS2 是否支持；
        // 加了无效字段可能让整份配置被判非法，宁可不写。
        let cfg = GsiConfig::local(48123, None);
        let text = cfg.render();
        assert!(
            !text.contains("phase_countdowns"),
            "不应包含未经验证的字段 phase_countdowns"
        );
    }

    #[test]
    fn render_matches_known_working_shape() {
        // 与实测运行的 SteelSeries 配置对比关键数值
        let cfg = GsiConfig::local(48123, None);
        let text = cfg.render();
        assert!(text.contains("\"buffer\"        \"0.10\""), "buffer 应与实测值一致");
        assert!(text.contains("\"throttle\"      \"0.10\""));
        assert!(text.contains("\"map\""), "map 必须在 data 里（GSI 需要它）");
        assert!(text.contains("\"round\""));
        assert!(text.contains("\"provider\""));
    }

    #[test]
    fn timeout_is_short_enough_for_realtime() {
        // 服务端只入队就返回，1 秒足够；太长会让 CS2 在异常时卡更久
        let cfg = GsiConfig::local(48123, None);
        assert!(cfg.timeout_ms <= 2000, "timeout 不宜过大");
    }

    #[test]
    fn validate_rejects_non_loopback_uri() {
        let mut cfg = GsiConfig::local(48123, None);
        cfg.uri = "http://0.0.0.0:48123/".to_owned();
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn validate_rejects_absurd_timeout() {
        let mut cfg = GsiConfig::local(48123, None);
        cfg.timeout_ms = 99;
        assert!(cfg.validate().is_err());
        cfg.timeout_ms = 10_001;
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn auth_token_rules() {
        assert!(GsiAuthToken::parse("short").is_none()); // 少于 8
        assert!(GsiAuthToken::parse(&"a".repeat(65)).is_none()); // 多于 64
        assert!(GsiAuthToken::parse("has space").is_none());
        assert!(GsiAuthToken::parse("good_TOKEN-123").is_some());
        assert!(GsiAuthToken::parse("").is_none());
    }

    #[test]
    fn generated_token_is_stable_shape() {
        let t1 = GsiAuthToken::generate();
        assert!(t1.as_str().starts_with("gm"));
        assert_eq!(t1.as_str().len(), 18);
        assert!(GsiAuthToken::parse(t1.as_str()).is_some());
    }

    #[test]
    fn last_quoted_grabs_path_value() {
        assert_eq!(
            SteamPaths::last_quoted("        \"path\"        \"D:\\\\SteamLibrary\""),
            Some("D:\\\\SteamLibrary")
        );
        assert_eq!(SteamPaths::last_quoted("no quotes here"), None);
    }

    #[test]
    fn installer_rejects_bad_file_name() {
        let dir = std::env::temp_dir();
        let cfg = GsiConfig::local(48123, None);
        let err = GsiConfigInstaller::install(&cfg, &dir, "evil.cfg");
        assert!(err.is_err(), "非 gamestate_integration_ 前缀应被拒绝");
    }

    #[test]
    fn installer_writes_config_and_backs_up_existing() {
        let dir = std::env::temp_dir().join(format!("gm-cfg-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建目录");
        let name = DEFAULT_CFG_NAME;

        // 先放一份「用户自己的」同名文件
        std::fs::write(dir.join(name), "\"user config\"").expect("写文件");

        let cfg = GsiConfig::local(48123, None);
        let path = GsiConfigInstaller::install(&cfg, &dir, name).expect("安装应成功");
        assert!(path.is_file());
        assert!(GsiConfigInstaller::is_installed(&dir, name));

        let backup = dir.join(format!("{name}.bak"));
        assert!(backup.is_file(), "已存在的配置应被备份");
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), "\"user config\"");

        assert!(GsiConfigInstaller::uninstall(&dir, name).expect("卸载应成功"));
        assert!(!GsiConfigInstaller::is_installed(&dir, name));
        assert!(!GsiConfigInstaller::uninstall(&dir, name).expect("重复卸载不报错"));

        std::fs::remove_dir_all(&dir).ok();
    }
}
