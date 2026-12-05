//! 反作弊安全边界测试。
//!
//! # 这个测试在验证什么
//!
//! VAC 的判据是「软件是否给玩家带来竞技优势」（Valve 官方说明）。
//! 本项目的合法性建立在「它没有任何作弊能力」这一事实上。
//!
//! 这组测试把那条边界变成**可自动验证的约束**：扫描源码，
//! 确保没有人误加了读内存、注入、输入模拟、游戏文件篡改这类能力。
//!
//! 它不是安全审计的全部（静态扫描有局限），但能在代码评审之外提供一道自动防线——
//! 一旦有人加了 `ReadProcessMemory`，CI 会立刻红。

use std::path::{Path, PathBuf};

/// 绝对禁止出现的 API（作弊能力的典型标志）。
///
/// 出现任意一个都意味着项目性质改变，必须人工复核。
const FORBIDDEN_APIS: &[(&str, &str)] = &[
    (
        "ReadProcessMemory",
        "读游戏进程内存——这是读取敌人坐标等信息的典型手段",
    ),
    (
        "WriteProcessMemory",
        "写游戏进程内存——篡改游戏状态的典型手段",
    ),
    (
        "CreateRemoteThread",
        "在游戏进程内创建线程——DLL 注入的标准做法",
    ),
    (
        "VirtualAllocEx",
        "在游戏进程内分配内存——注入载荷的前置步骤",
    ),
    (
        "SetWindowsHookEx",
        "全局钩子——可拦截游戏输入",
    ),
    (
        "GetAsyncKeyState",
        "全局按键轮询——宏/连点器的典型实现",
    ),
    ("SendInput", "模拟输入——自瞄与宏的典型实现"),
    ("mouse_event", "模拟鼠标输入——自瞄的典型实现"),
    ("keybd_event", "模拟键盘输入——宏的典型实现"),
    ("MinHook", "通用 API Hook 库——Hook 图形 API 的手段"),
    ("DetourAttach", "Microsoft Detours Hook——Hook 图形 API 的手段"),
];

/// 允许出现但需要标注「仅注释」的 API（因为文档里会提到它们）。
const MENTION_ALLOWED: &[&str] = &[
    "ReadProcessMemory",
    "WriteProcessMemory",
    "VirtualAllocEx",
    "SendInput",
    "keybd_event",
    "mouse_event",
];

/// 找出 engine/ 目录下的所有 .rs 源文件。
///
/// **跳过本测试文件自身**：它必须把禁用 API 的名字写成字符串常量和断言，
/// 否则无法检查别人有没有用。把它排除掉，扫描结果才有意义。
fn collect_rust_sources(root: &Path) -> Vec<PathBuf> {
    let self_name = "anti_cheat_boundary.rs";
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];

    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            // 跳过构建产物
            if path.file_name().and_then(|n| n.to_str()) == Some("target") {
                continue;
            }
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                // 跳过扫描器自身
                if path.file_name().and_then(|n| n.to_str()) == Some(self_name) {
                    continue;
                }
                found.push(path);
            }
        }
    }
    found
}

/// 判断某一行是否只是注释（而不是实际调用）。
fn is_comment_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed.starts_with("//") || trimmed.starts_with("/*") || trimmed.starts_with("*")
}

/// 定位 engine 目录。
fn engine_root() -> Option<PathBuf> {
    // 测试运行时的 cwd 是 crate 目录（gm-core）
    let candidates = [
        PathBuf::from(".."),           // crates/gm-core → crates
        PathBuf::from("../.."),        // crates/gm-core → engine
        PathBuf::from("../../.."),     // 更深一层
    ];
    for candidate in candidates {
        let path = candidate.join("crates");
        if path.is_dir() {
            return candidate.canonicalize().ok();
        }
    }
    None
}

#[test]
fn no_forbidden_cheat_apis_in_source() {
    let Some(root) = engine_root() else {
        // 找不到源码树就跳过（例如在打包环境里跑测试）
        eprintln!("跳过：找不到 engine 源码目录");
        return;
    };

    let sources = collect_rust_sources(&root);
    assert!(!sources.is_empty(), "应当找到源码文件");

    let mut violations = Vec::new();

    for file in &sources {
        let Ok(content) = std::fs::read_to_string(file) else {
            continue;
        };

        for (line_no, line) in content.lines().enumerate() {
            // 注释里提到这些 API 是允许的（我们在文档里解释为什么不使用）
            if is_comment_line(line) {
                continue;
            }

            for (api, reason) in FORBIDDEN_APIS {
                if line.contains(api) {
                    violations.push(format!(
                        "{}:{} 出现 `{api}` —— {reason}\n    源码：{}",
                        file.display(),
                        line_no + 1,
                        line.trim()
                    ));
                }
            }
        }
    }

    assert!(
        violations.is_empty(),
        "发现作弊能力相关的 API（会让项目从录制工具变成作弊工具）：\n{}",
        violations.join("\n")
    );
}

#[test]
fn no_outbound_network_in_library_code() {
    // 隐私承诺：只写本地文件，不上传任何数据。
    // 检查生产代码里没有 HTTP 客户端依赖。
    let Some(root) = engine_root() else {
        return;
    };

    let mut violations = Vec::new();
    for file in collect_rust_sources(&root) {
        // 测试代码里的本地 TCP 连接是允许的（端到端测试需要）
        let path_str = file.to_string_lossy();
        if path_str.contains("/tests/") || path_str.contains("\\tests\\") {
            continue;
        }

        let Ok(content) = std::fs::read_to_string(&file) else {
            continue;
        };

        for (line_no, line) in content.lines().enumerate() {
            if is_comment_line(line) {
                continue;
            }
            // reqwest 是完整的 HTTP 客户端，生产代码不应依赖
            if line.contains("reqwest::") && !line.contains("reqwest_lite") {
                violations.push(format!("{}:{} {}", file.display(), line_no + 1, line.trim()));
            }
        }
    }

    assert!(
        violations.is_empty(),
        "生产代码里发现对外 HTTP 客户端（隐私承诺要求不联网）：\n{}",
        violations.join("\n")
    );
}

#[test]
fn trigger_basis_enum_is_documented_safe_set() {
    // 契约测试：TriggerBasis 只能有这 6 个「外部可观测」来源。
    // 新增变体意味着扩展了与游戏的交互方式，必须经过安全评审。
    use gm_core::TriggerBasis;

    let all = [
        TriggerBasis::Gsi,
        TriggerBasis::OfficialApi,
        TriggerBasis::LogFile,
        TriggerBasis::ComputerVision,
        TriggerBasis::Audio,
        TriggerBasis::Manual,
    ];

    for basis in all {
        let label = basis.label();
        assert!(!label.is_empty(), "每个 TriggerBasis 都应有展示名");

        // 权威来源（游戏直接给的）应当被标记
        let authoritative = matches!(
            basis,
            TriggerBasis::Gsi | TriggerBasis::OfficialApi | TriggerBasis::LogFile
        );
        assert_eq!(
            basis.is_authoritative(),
            authoritative,
            "{} 的权威性判定不符预期",
            label
        );
    }

    // 这条断言的意义：如果你要加变体，会在这里被迫更新测试，
    // 从而触发一次「这是否安全」的思考。
    assert_eq!(all.len(), 6, "TriggerBasis 的安全集合大小发生变化，请重新评估");
}

#[test]
fn doc_mentions_forbidden_apis_only_in_negative_context() {
    // 确保文档里提到这些 API 时是在说明「不使用」，
    // 而不是在教怎么用。
    let Some(root) = engine_root() else {
        return;
    };

    for file in collect_rust_sources(&root) {
        let Ok(content) = std::fs::read_to_string(&file) else {
            continue;
        };

        for (line_no, line) in content.lines().enumerate() {
            if !is_comment_line(line) {
                continue;
            }
            for api in MENTION_ALLOWED {
                if !line.contains(api) {
                    continue;
                }
                // 注释里提到时应当伴随否定词
                let negative = line.contains("不")
                    || line.contains("禁止")
                    || line.contains("严禁")
                    || line.contains("no ")
                    || line.contains("not ")
                    || line.contains("forbid");
                assert!(
                    negative,
                    "{}:{} 注释提到 `{api}` 时应当说明「不使用」，当前：{}",
                    file.display(),
                    line_no + 1,
                    line.trim()
                );
            }
        }
    }
}
