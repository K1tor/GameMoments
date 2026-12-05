//! 生成一份可直接使用的 CS2 GSI 配置。
//!
//! 用法：
//! ```text
//! cargo run -p gm-trigger --example gen_cfg -- --port 48123
//! cargo run -p gm-trigger --example gen_cfg -- --port 48123 --token gm0123456789abcdef
//! ```

use gm_trigger::gsi_cfg::{GsiAuthToken, GsiConfig};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let port: u16 = args
        .iter()
        .position(|a| a == "--port")
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.parse().ok())
        .unwrap_or(48123);
    let token = args
        .iter()
        .position(|a| a == "--token")
        .and_then(|i| args.get(i + 1))
        .and_then(|t| GsiAuthToken::parse(t));

    let config = GsiConfig::local(port, token);
    if let Err(err) = config.validate() {
        eprintln!("配置非法：{err}");
        std::process::exit(1);
    }

    println!("{}", config.render());
    eprintln!("--- 校验通过：uri={} timeout={}ms ---", config.uri, config.timeout_ms);
}
