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
    /// 推送超时（毫秒）。CS2 建议 100~2000。
    pub timeout_ms: u32,
    /// 推送缓冲（秒）。
    pub buffer_seconds: f64,
    /// 推送节流（秒）：0 表示每帧都推。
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
    #[must_use]
    pub fn local(port: u16, token: Option<GsiAuthToken>) -> Self {
        Self {
            name: "GameMoments".to_owned(),
            uri: format!("http://127.0.0.1:{port}/"),
            auth_token: token,
            timeout_ms: 1000,
            buffer_seconds: 5.0,
            throttle_seconds: 0.1,
            include_player: true,
            include_round: true,
            include_map: false,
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
        out.push_str("    \"data\"\n    {\n");

        if let Some(token) = &self.auth_token {
            out.push_str("        \"auth\"\n        {\n");
            out.push_str(&format!("            \"token\" \"{}\"\n", token.as_str()));
            out.push_str("        }\n");
        }

        if self.include_player {
            out.push_str("        \"player_id\"            \"1\"\n");
            out.push_str("        \"player_state\"         \"1\"\n");
            out.push_str("        \"player_weapons\"       \"0\"\n");
            out.push_str("        \"player_match_stats\"   \"1\"\n");
        }
        if self.include_round {
            out.push_str("        \"round\"                \"1\"\n");
            out.push_str("        \"phase_countdowns\"     \"1\"\n");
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

        std::fs::write(&target, config.render()).map_err(|err| EngineError::GsiConfigWrite {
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
    fn map_block_is_off_by_default_but_can_be_enabled() {
        let mut cfg = GsiConfig::local(48123, None);
        assert!(!cfg.render().contains("\"map\""));
        cfg.include_map = true;
        assert!(cfg.render().contains("\"map\""));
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
