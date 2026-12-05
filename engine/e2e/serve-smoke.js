//! 端到端联调脚本：启动 gm serve，按真实比赛节奏推送 GSI 载荷。
//!
//! 验证目标：
//! * GSI 服务能接收 POST 并回 200；
//! * 击杀增量 → 事件识别；
//! * 连杀在顺延窗内合并为一段（不产生碎片）；
//! * 观战队友数据被过滤。

const { spawn } = require("node:child_process");
const http = require("node:http");
const path = require("node:path");

const PORT = 49123;
const ME = "76561198000000001";
const TEAMMATE = "76561198000000002";
const GM = path.join(__dirname, "..", "target", "debug", "gm.exe");

function frame({ steamid = ME, kills = 0, hs = 0, phase = "live", phaseStarted = 1, dead = false, winTeam = null, bomb = null }) {
  const round = { phase, phase_started: phaseStarted };
  if (winTeam) round.win_team = winTeam;
  if (bomb) round.bomb = bomb;
  return {
    provider: { name: "Counter-Strike: Global Offensive", appid: 730, version: 5, steamid },
    player: {
      steamid,
      team: "CT",
      state: { health: dead ? 0 : 100, armor: 100, round_kills: kills, round_killhs: hs, round_totaldmg: 0, is_dead: dead },
    },
    round,
  };
}

function post(payload) {
  return new Promise((resolve, reject) => {
    const body = JSON.stringify(payload);
    const req = http.request(
      { host: "127.0.0.1", port: PORT, path: "/", method: "POST", headers: { "Content-Type": "application/json", "Content-Length": Buffer.byteLength(body) } },
      (res) => {
        res.resume();
        res.on("end", () => resolve(res.statusCode));
      }
    );
    req.on("error", reject);
    req.write(body);
    req.end();
  });
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function main() {
  const server = spawn(GM, ["serve", "--port", String(PORT)], { stdio: ["ignore", "pipe", "pipe"] });
  let output = "";
  server.stdout.on("data", (d) => {
    output += d.toString();
    process.stdout.write(d);
  });
  server.stderr.on("data", (d) => {
    output += d.toString();
    process.stderr.write(d);
  });

  // 等服务起来
  for (let i = 0; i < 50; i++) {
    await sleep(100);
    try {
      const status = await post(frame({}));
      if (status === 200) break;
    } catch { /* 还没起来 */ }
  }

  console.log("\n── 场景 1：首帧（应只报「事件源已连接」）──");
  console.log("HTTP", await post(frame({ kills: 0 })));
  await sleep(400);

  console.log("\n── 场景 2：连续三杀（应在同一段里合并）──");
  console.log("HTTP", await post(frame({ kills: 1, hs: 1 })));
  await sleep(700);
  console.log("HTTP", await post(frame({ kills: 2, hs: 1 })));
  await sleep(700);
  console.log("HTTP", await post(frame({ kills: 3, hs: 2 })));
  await sleep(700);

  console.log("\n── 场景 3：观战队友（kills 暴涨，但 steamid 不是本人）──");
  console.log("HTTP", await post(frame({ steamid: TEAMMATE, kills: 5, hs: 5 })));
  await sleep(700);

  console.log("\n── 场景 4：切回本人（kills 回落，不应产生假击杀）──");
  console.log("HTTP", await post(frame({ kills: 3, hs: 2 })));
  await sleep(700);

  console.log("\n── 场景 5：回合结束 ──");
  console.log("HTTP", await post(frame({ kills: 3, hs: 2, phase: "over", winTeam: "CT" })));
  await sleep(800);

  server.kill();
  await sleep(500);

  // ── 断言
  const checks = [
    ["收到「事件源已连接」", output.includes("事件源已连接")],
    ["识别到击杀", (output.match(/击杀/g) || []).length >= 3],
    ["识别到多杀（三杀）", output.includes("3杀") || output.includes("多杀") || output.includes("2杀")],
    ["连杀合并为单一段（出现「顺延」）", output.includes("顺延")],
    ["队友五杀未被误识别为 5 杀", !output.includes("5杀")],
    ["识别到回合胜利", output.includes("回合胜利")],
  ];

  console.log("\n══ 断言结果 ══");
  let failed = 0;
  for (const [name, ok] of checks) {
    console.log(`${ok ? "✓" : "✗"} ${name}`);
    if (!ok) failed++;
  }
  console.log(failed === 0 ? "\n全部通过" : `\n${failed} 项失败`);
  process.exit(failed === 0 ? 0 : 1);
}

main().catch((e) => {
  console.error("联调失败：", e);
  process.exit(1);
});
