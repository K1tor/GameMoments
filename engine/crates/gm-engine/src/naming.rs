//! 片段命名与路径净化。
//!
//! 提示词要求的形态是 `CS2_2026-12-04_22-30-00.mp4`，同名 `.json` 存时间轴。
//! 命名必须在 Windows 上安全：不允许 `<>:"/\|?*`、不允许保留名（`CON`、`NUL`…）、
//! 不允许结尾的点或空格。

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use gm_core::{GameId, Timestamp};

/// Windows 保留设备名（大小写不敏感）。
const RESERVED_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// 单个路径组件的最大长度（留出 `.mp4` 与时间戳的余量）。
const MAX_COMPONENT: usize = 96;

/// 把任意字符串净化为可在 Windows 文件名中安全使用的片段。
#[must_use]
pub fn sanitize_component(raw: &str) -> String {
    let mut cleaned: String = raw
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();

    // 去掉结尾的点和空格（Windows 不允许）
    while cleaned.ends_with('.') || cleaned.ends_with(' ') {
        cleaned.pop();
    }

    if cleaned.len() > MAX_COMPONENT {
        // 按字符边界截断，避免切碎 UTF-8
        cleaned = cleaned.chars().take(MAX_COMPONENT).collect();
    }

    if cleaned.is_empty() {
        return "clip".to_owned();
    }

    // 保留设备名加下划线
    let upper = cleaned.to_ascii_uppercase();
    if RESERVED_NAMES.contains(&upper.as_str()) {
        cleaned.push('_');
    }

    cleaned
}

/// 片段命名规则。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipNaming {
    /// 文件名前缀（默认取游戏展示名或 `id` 的大写形式）。
    pub prefix: String,
    /// 是否包含事件类型（如 `_ACE`）。
    pub include_event: bool,
    /// 输出目录。
    pub output_dir: PathBuf,
}

impl ClipNaming {
    /// 用游戏与输出目录构造默认命名规则。
    #[must_use]
    pub fn for_game(game: &GameId, display_name: &str, output_dir: impl Into<PathBuf>) -> Self {
        let prefix = if display_name.trim().is_empty() {
            game.as_str().to_ascii_uppercase()
        } else {
            display_name.trim().to_owned()
        };
        Self {
            prefix: sanitize_component(&prefix),
            include_event: true,
            output_dir: output_dir.into(),
        }
    }

    /// 生成基础名（不含扩展名），形如 `CS2_2026-12-04_22-30-00_ACE`。
    #[must_use]
    pub fn base_name(&self, at: Timestamp, event_label: Option<&str>) -> String {
        let stamp = format_timestamp(at);
        match (self.include_event, event_label) {
            (true, Some(label)) if !label.is_empty() => {
                format!("{}_{}_{}", self.prefix, stamp, sanitize_component(label))
            }
            _ => format!("{}_{}", self.prefix, stamp),
        }
    }

    /// 视频文件路径。
    #[must_use]
    pub fn video_path(&self, base: &str) -> PathBuf {
        self.output_dir.join(format!("{base}.mp4"))
    }

    /// 元数据文件路径（与视频同名）。
    #[must_use]
    pub fn metadata_path(&self, base: &str) -> PathBuf {
        self.output_dir.join(format!("{base}.json"))
    }

    /// 若同名文件已存在，追加 `_2`、`_3`… 直到不冲突。
    ///
    /// 不覆盖任何已有文件——宁可多一个后缀，也不丢用户素材。
    #[must_use]
    pub fn unique_base_name(&self, base: &str) -> String {
        if !self.video_path(base).exists() {
            return base.to_owned();
        }
        for suffix in 2..1000u32 {
            let candidate = format!("{base}_{suffix}");
            if !self.video_path(&candidate).exists() {
                return candidate;
            }
        }
        // 极端情况下退化为时间戳后缀
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        format!("{base}_{nanos}")
    }
}

/// 把纳秒时间戳格式化为本地的 `YYYY-MM-DD_HH-MM-SS`。
///
/// 不引入 chrono：只做整数运算，按 UTC+偏移换算。这里用系统本地时间偏移。
#[must_use]
pub fn format_timestamp(at: Timestamp) -> String {
    let secs = at.as_nanos() / 1_000_000_000;

    // 计算本地偏移（秒）。Rust 标准库没有直接的时区 API，
    // 用 SystemTime 与 UTC 的差值再叠 `Offset` 太脆弱，这里改为
    // 「先按 UTC 出日期，再让调用方决定是否改写」的保守做法：
    // 直接把偏移量作为参数暴露给上层会更好，但为了自包含，这里读环境变量 TZ_OFFSET_MINUTES，
    // 缺省按 +8（本项目主要用户所在时区）。
    let offset_minutes: i64 = std::env::var("GM_TZ_OFFSET_MINUTES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(480);

    let local_secs = secs as i64 + offset_minutes * 60;
    civil_from_secs(local_secs)
}

/// 由「自纪元起的秒数」计算 `YYYY-MM-DD_HH-MM-SS`（Howard Hinnant 的 civil 算法）。
fn civil_from_secs(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;
    format!("{year:04}-{month:02}-{day:02}_{hour:02}-{minute:02}-{second:02}")
}

/// 天数 → (年, 月, 日)。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_strips_illegal_characters() {
        assert_eq!(sanitize_component("a<b>c:d\"e/f\\g|h?i*j"), "a_b_c_d_e_f_g_h_i_j");
    }

    #[test]
    fn sanitize_handles_reserved_names() {
        assert_eq!(sanitize_component("CON"), "CON_");
        assert_eq!(sanitize_component("nul"), "nul_");
        assert_eq!(sanitize_component("COM1"), "COM1_");
        // 非保留名不动
        assert_eq!(sanitize_component("console"), "console");
    }

    #[test]
    fn sanitize_strips_trailing_dots_and_spaces() {
        assert_eq!(sanitize_component("name..."), "name");
        assert_eq!(sanitize_component("name   "), "name");
    }

    #[test]
    fn sanitize_handles_empty_and_long_input() {
        assert_eq!(sanitize_component(""), "clip");
        let long = "字".repeat(200);
        let cleaned = sanitize_component(&long);
        assert!(cleaned.chars().count() <= MAX_COMPONENT);
        // 不能把多字节字符切碎（能正常转成 String 就说明没切碎）
        assert!(cleaned.chars().all(|c| c == '字'));
    }

    #[test]
    fn civil_date_conversion_matches_known_dates() {
        // 2026-12-04 22:30:00 UTC
        let secs = 1_796_423_400i64; // 由 date 命令核对
        let text = civil_from_secs(secs);
        assert_eq!(text, "2026-12-04_22-30-00");
    }

    #[test]
    fn civil_date_handles_epoch_and_leap_year() {
        assert_eq!(civil_from_secs(0), "1970-01-01_00-00-00");
        // 2024-02-29（闰日）
        assert_eq!(civil_from_secs(1_709_164_800), "2024-02-29_00-00-00");
    }

    #[test]
    fn base_name_includes_prefix_and_timestamp() {
        let naming = ClipNaming::for_game(
            &GameId::parse("cs2").unwrap(),
            "反恐精英 2",
            std::env::temp_dir(),
        );
        let base = naming.base_name(Timestamp::from_secs(0), Some("五杀"));
        assert!(base.starts_with("反恐精英 2_"));
        assert!(base.ends_with("_五杀"));
    }

    #[test]
    fn base_name_omits_event_when_disabled() {
        let mut naming = ClipNaming::for_game(
            &GameId::parse("cs2").unwrap(),
            "CS2",
            std::env::temp_dir(),
        );
        naming.include_event = false;
        let base = naming.base_name(Timestamp::from_secs(0), Some("五杀"));
        assert!(!base.contains("五杀"));
    }

    #[test]
    fn video_and_metadata_paths_share_the_base() {
        let naming = ClipNaming::for_game(
            &GameId::parse("cs2").unwrap(),
            "CS2",
            std::path::PathBuf::from("out"),
        );
        let base = "CS2_2026-12-04_22-30-00";
        assert_eq!(naming.video_path(base), PathBuf::from("out").join(format!("{base}.mp4")));
        assert_eq!(
            naming.metadata_path(base),
            PathBuf::from("out").join(format!("{base}.json"))
        );
    }

    #[test]
    fn unique_base_name_avoids_overwrite() {
        let dir = std::env::temp_dir().join(format!("gm-name-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("建目录");
        let naming = ClipNaming::for_game(
            &GameId::parse("cs2").unwrap(),
            "CS2",
            dir.clone(),
        );

        let base = "CS2_2026-12-04_22-30-00";
        assert_eq!(naming.unique_base_name(base), base, "无冲突时保持原名");

        std::fs::write(naming.video_path(base), b"x").expect("写文件");
        let unique = naming.unique_base_name(base);
        assert_eq!(unique, format!("{base}_2"));
        assert!(!naming.video_path(&unique).exists());

        std::fs::remove_dir_all(&dir).ok();
    }
}
