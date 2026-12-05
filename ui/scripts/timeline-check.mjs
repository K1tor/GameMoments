/**
 * 时间轴组件的逻辑验证（不依赖浏览器）。
 *
 * 抽出与 React 无关的纯函数重新实现一遍同样的算法，用于交叉验证
 * `ClipTimeline.tsx` 里的车道分配规则是否正确。
 *
 * 注意：这不是「替代」组件测试，而是把**算法**单独钉住——
 * 车道分配一旦错了（比如密集五杀叠成一坨），界面上很难一眼看出来，
 * 但用数据一测就露馅。
 */

const MIN_MARKER_GAP = 0.018;
const MAX_LANES = 4;

function placeMarkers(markers, duration) {
  if (duration <= 0) return [];
  const sorted = [...markers].sort((a, b) => a.offset_seconds - b.offset_seconds);
  const lanes = [];
  const placed = [];

  for (const marker of sorted) {
    const ratio = Math.min(1, Math.max(0, marker.offset_seconds / duration));

    let lane = 0;
    for (; lane < lanes.length; lane += 1) {
      const laneItems = lanes[lane];
      const last = laneItems[laneItems.length - 1];
      if (!last || ratio - last.ratio >= MIN_MARKER_GAP) break;
    }

    if (lane === lanes.length) {
      if (lanes.length < MAX_LANES) {
        lanes.push([]);
      } else {
        lane = MAX_LANES - 1;
      }
    }

    const entry = { marker, ratio, lane };
    lanes[lane].push(entry);
    placed.push(entry);
  }
  return placed;
}

function marker(kind, offset) {
  return { kind, label: kind, offset_seconds: offset, at: 0, confidence: 1, priority: 50 };
}

const checks = [];
function check(name, fn) {
  try {
    fn();
    checks.push([name, true, ""]);
  } catch (e) {
    checks.push([name, false, e.message]);
  }
}

function assert(cond, msg) {
  if (!cond) throw new Error(msg);
}

check("20 秒片段的 4 个分散打点都在车道 0", () => {
  const placed = placeMarkers(
    [marker("kill", 2), marker("kill", 6), marker("kill", 10), marker("kill", 14)],
    20,
  );
  assert(placed.length === 4, `应有 4 个打点，实际 ${placed.length}`);
  assert(placed.every((p) => p.lane === 0), "分散打点不应占用新车道");
});

check("五杀密集打点会错行车避免重叠", () => {
  // 1.2 秒内连落 5 个点：20 秒片段里间距 = 0.06 / 5 ≈ 0.012 < 0.018
  const placed = placeMarkers(
    [0, 0.3, 0.6, 0.9, 1.2].map((t) => marker("kill", t)),
    20,
  );
  const lanesUsed = new Set(placed.map((p) => p.lane));
  assert(lanesUsed.size >= 2, `密集打点应至少用 2 条车道，实际 ${lanesUsed.size}`);
});

check("打点位置比例正确", () => {
  const placed = placeMarkers([marker("kill", 10)], 40);
  assert(Math.abs(placed[0].ratio - 0.25) < 1e-9, `比例应为 0.25，实际 ${placed[0].ratio}`);
});

check("超范围的 offset 被钳制到 0..1", () => {
  const placed = placeMarkers([marker("kill", -5), marker("kill", 999)], 20);
  assert(placed[0].ratio === 0, "负 offset 应钳到 0");
  assert(placed[1].ratio === 1, "超出时长的 offset 应钳到 1");
});

check("时长为 0 时返回空数组", () => {
  assert(placeMarkers([marker("kill", 1)], 0).length === 0, "0 时长不应产生打点");
});

check("乱序输入会被排序", () => {
  const placed = placeMarkers(
    [marker("kill", 8), marker("kill", 2), marker("kill", 5)],
    10,
  );
  const offsets = placed.map((p) => p.marker.offset_seconds);
  assert(
    offsets.join(",") === "2,5,8",
    `应升序排列，实际 ${offsets.join(",")}`,
  );
});

check("车道数上限为 4（防止时间轴过高）", () => {
  // 大量零间距打点
  const many = Array.from({ length: 30 }, (_, i) => marker("kill", i * 0.01));
  const placed = placeMarkers(many, 20);
  const maxLane = Math.max(...placed.map((p) => p.lane));
  assert(maxLane <= 3, `车道索引应 ≤ 3，实际 ${maxLane}`);
});

let failed = 0;
for (const [name, ok, msg] of checks) {
  console.log(`${ok ? "✓" : "✗"} ${name}${ok ? "" : `  — ${msg}`}`);
  if (!ok) failed += 1;
}
console.log(failed === 0 ? "\n时间轴算法全部通过" : `\n${failed} 项失败`);
process.exit(failed === 0 ? 0 : 1);
