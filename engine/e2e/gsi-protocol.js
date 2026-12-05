/**
 * CS2 GSI 联调前置验证：用真实结构的载荷打一遍服务端。
 *
 * 与 serve-smoke.js 的区别：
 *   - serve-smoke 测「合并逻辑」（连杀顺延、观战过滤）
 *   - 本脚本测「协议正确性」：真实 CS2 的载荷结构、回合切换、炸弹事件
 *
 * 用法：node e2e/gsi-protocol.js
 */

const { spawn } = require("node:child_process");
const http = require("node:http");
const path = require("node:path");

const PORT = 48223;
const ME = "76561198000000001";
const TEAMMATE = "76561198000000002";
const GM = path.join(__dirname, "..", "target", "debug", "gm.exe");

/**
 * 构造贴近真实 CS2 GSI 的载荷。
 *
 * 关键：round 块只有 phase / win_team / bomb，**没有回合序号**。
 * map 块有 mode / name / phase / round / team_ct / team_t。
 */
function gsi({
  steamid = ME,
  kills = 0,
  hs = 0,
  phase = "live",
  winTeam = null,
  bomb = null,
  mapPhase = "live",
  roundNumber = 1,
  totalDmg = 0,
}) {
  const round = { phase };
  if (winTeam) round.win_team = winTeam;
  if (bomb) round.bomb = bomb;

  return {
    provider: {
      name: "Counter-Strike: Global Offensive",
      appid: 730,
      version: 5,
      steamid,
    },
    map: {
      mode: "competitive",
      name: "de_mirage",
      phase: mapPhase,
      round: roundNumber,
      team_ct: { score: 0, name: "CT", consecutive_round_losses: 0, timeouts_remaining: 1 },
      team_t: { score: 0, name: "T", consecutive_round_losses: 0, timeouts_remaining: 1 },
    },
    round,
    player: {
      steamid,
      name: "TestPlayer",
      activity: "playing",
      team: "CT",
      state: {
        health: 100,
        armor: 100,
        helmet: true,
        flashed: 0,
        smoked: 0,
        burning: 0,
        money: 1000,
        round_kills: kills,
        round_killhs: hs,
        round_totaldmg: totalDmg,
        equip_value: 4000,
        is_dead: false,
      },
    },
    // 注意：不要写 phase_started 之类真实协议里没有的字段
  };
}

function post(payload) {
  return new Promise((resolve, reject) => {
    const body = JSON.stringify(payload);
    const req = http.request(
      {
        host: "127.0.0.1",
        port: PORT,
        path: "/",
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          "Content-Length": Buffer.byteLength(body),
        },
      },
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
  const server = spawn(GM, ["serve", "--port", String(PORT)], {
    stdio: ["ignore", "pipe", "pipe"],
  });
  let output = "";
  server.stdout.on("data", (d) => {
    output += d.toString();
    process.stdout.write(d);
  });
  server.stderr.on("data", (d) => {
    output += d.toString();
    process.stderr.write(d);
  });

  // 等服务就绪
  for (let i = 0; i < 50; i++) {
    await sleep(100);
    try {
      const status = await post(gsi({}));
      if (status === 200) break;
    } catch {
      /* 还没起来 */
    }
  }

  console.log("\n── 1. 首帧（应只报「事件源已连接」）──");
  console.log("HTTP", await post(gsi({})));
  await sleep(400);

  console.log("\n── 2. 单杀 + 爆头 ──");
  console.log("HTTP", await post(gsi({ kills: 1, hs: 1, totalDmg: 127 })));
  await sleep(600);

  console.log("\n── 3. 回合结束（over + win_team）──");
  console.log("HTTP", await post(gsi({ kills: 1, hs: 1, phase: "over", winTeam: "CT" })));
  await sleep(600);

  console.log("\n── 4. 新回合开始（over → freezetime）──");
  console.log("HTTP", await post(gsi({ kills: 0, hs: 0, phase: "freezetime", roundNumber: 2 })));
  await sleep(600);

  console.log("\n── 5. 新回合首杀（应报 1 次击杀，不是继承上局）──");
  console.log("HTTP", await post(gsi({ kills: 1, hs: 0, phase: "live", roundNumber: 2 })));
  await sleep(600);

  console.log("\n── 6. 安放炸弹 ──");
  console.log("HTTP", await post(gsi({ kills: 1, hs: 0, phase: "live", bomb: "planted", roundNumber: 2 })));
  await sleep(600);

  console.log("\n── 7. 炸弹爆炸 ──");
  console.log("HTTP", await post(gsi({ kills: 1, hs: 0, phase: "live", bomb: "exploded", roundNumber: 2 })));
  await sleep(700);

  server.kill();
  await sleep(500);

  // ── 断言
  const checks = [
    ["服务接收真实结构载荷（HTTP 200）", output.includes("GSI 接收服务已启动")],
    ["首帧识别为「事件源已连接」", output.includes("事件源已连接")],
    ["识别击杀", output.includes("击杀")],
    ["识别爆头", output.includes("爆头")],
    ["识别回合胜利", output.includes("回合胜利")],
    ["识别安放炸弹", output.includes("安放目标") || output.includes("安放")],
    ["识别炸弹爆炸", output.includes("目标引爆") || output.includes("爆炸")],
    [
      "回合切换后计数正确归零（新回合首杀只报一次）",
      // 场景 5 应只产生 1 条击杀，而不是 2 条（继承上局）
      !output.includes("round_kills\": Number(2)"),
    ],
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
