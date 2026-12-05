#!/usr/bin/env node
/**
 * 通过 GitHub Contents API 推送单个提交（绕过 github.com 网络问题）。
 *
 * 适用场景：本机 github.com:443 间歇性 Connection reset，但 api.github.com 可用。
 * 限制：只适合少量文件的提交（每个文件一次 API 调用），不适合大提交。
 *
 * 用法：node tools/push-via-api.mjs
 */

import { execSync } from "node:child_process";
import { readFileSync, existsSync } from "node:fs";
import path from "node:path";

const REPO = "K1tor/GameMoments";
const BRANCH = "main";

function sh(cmd) {
  return execSync(cmd, { encoding: "utf8" }).trim();
}

async function ghApi(endpoint, options = {}) {
  const args = ["gh", "api", endpoint];
  if (options.method) args.push("--method", options.method);
  if (options.inputFile) args.push("--input", options.inputFile);
  if (options.jq) args.push("--jq", options.jq);
  for (const [k, v] of Object.entries(options.fields ?? {})) {
    args.push("-f", `${k}=${v}`);
  }

  const out = execSync(args.map((a) => JSON.stringify(a)).join(" "), {
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
  });
  return out.trim();
}

async function main() {
  const localSha = sh("git rev-parse HEAD");
  const parentSha = sh("git rev-parse HEAD~1");
  const message = sh("git log -1 --pretty=%B");

  console.log(`本地 HEAD : ${localSha}`);
  console.log(`父提交    : ${parentSha}`);

  const remoteSha = JSON.parse(
    execSync(
      `gh api "repos/${REPO}/git/ref/heads/${BRANCH}"`,
      { encoding: "utf8" }
    )
  ).object.sha;
  console.log(`远程 ${BRANCH} : ${remoteSha}`);

  if (remoteSha === localSha) {
    console.log("✓ 远程已是最新");
    return;
  }

  // 远程 HEAD 可能不是本地父提交的字面 sha，而是同内容的 API 重建版本
  // （因为前面用 API 推送过，sha 变了但 tree 相同）。
  // 判定标准：远程 commit 的 tree == 本地父提交的 tree。
  const remoteCommit = JSON.parse(
    execSync(`gh api "repos/${REPO}/git/commits/${remoteSha}"`, {
      encoding: "utf8",
    })
  );
  const remoteTree = remoteCommit.tree.sha;
  // 注意：不能用 sh(`git rev-parse ${sha}^{tree}`)，`^{tree}` 会被 shell 当重定向。
  const parentTree = sh(`git rev-parse "${parentSha}^\{tree\}"`);
  console.log(`远程 tree    : ${remoteTree}`);
  console.log(`父提交 tree  : ${parentTree}`);

  const sameContent = remoteTree === parentTree;
  if (remoteSha !== parentSha && !sameContent) {
    console.error("\n!! 远程 HEAD 与本地父提交内容不一致，可能有他人提交，中止");
    console.error(`   远程 sha : ${remoteSha}`);
    console.error(`   父提交   : ${parentSha}`);
    process.exit(1);
  }
  if (remoteSha !== parentSha && sameContent) {
    console.log("(远程 sha 与本地父提交不同，但 tree 相同——同内容的 API 重建版本，继续)");
  }

  // 列出本次改动
  const changed = sh(`git diff --name-status ${parentSha} ${localSha}`)
    .split("\n")
    .filter(Boolean)
    .map((line) => {
      const [status, ...rest] = line.split("\t");
      return { status: status[0], file: rest.join("\t") };
    });

  console.log(`\n改动文件：${changed.length} 个`);

  // 用 Contents API 逐个提交会生成多个 commit，不理想。
  // 改用：先取远程当前 tree，创建新 tree（内联内容），再建 commit。
  const baseTree = JSON.parse(
    execSync(`gh api "repos/${REPO}/git/commits/${remoteSha}"`, {
      encoding: "utf8",
    })
  ).tree.sha;
  console.log(`远程 base tree : ${baseTree}`);

  // 构造 tree 条目
  const entries = [];
  for (const { status, file } of changed) {
    const abs = path.resolve(file);
    if (status === "D") {
      entries.push({ path: file, mode: "100644", type: "blob", sha: null });
      continue;
    }
    if (!existsSync(abs)) {
      console.error(`文件不存在，跳过：${file}`);
      continue;
    }
    const content = readFileSync(abs);
    // 用 blob API 上传内容（大文件也安全）
    const blobSha = execSync(
      `gh api "repos/${REPO}/git/blobs" --method POST --input - --jq ".sha"`,
      { input: JSON.stringify({ content: content.toString("base64"), encoding: "base64" }), encoding: "utf8" }
    ).trim();
    const mode = sh(`git ls-files -s "${file}"`).split(" ")[0] || "100644";
    entries.push({ path: file, mode, type: "blob", sha: blobSha });
    console.log(`  blob ${file} → ${blobSha.slice(0, 8)}`);
  }

  // 创建新 tree
  const treePayload = { base_tree: baseTree, tree: entries };
  const treeSha = execSync(
    `gh api "repos/${REPO}/git/trees" --method POST --input - --jq ".sha"`,
    { input: JSON.stringify(treePayload), encoding: "utf8" }
  ).trim();
  console.log(`新 tree : ${treeSha}`);

  // 创建 commit
  const commitPayload = { message, tree: treeSha, parents: [remoteSha] };
  const newSha = execSync(
    `gh api "repos/${REPO}/git/commits" --method POST --input - --jq ".sha"`,
    { input: JSON.stringify(commitPayload), encoding: "utf8" }
  ).trim();
  console.log(`新 commit : ${newSha}`);

  // 更新引用（force，因为 sha 会变）
  execSync(
    `gh api "repos/${REPO}/git/refs/heads/${BRANCH}" --method PATCH --input -`,
    {
      input: JSON.stringify({ sha: newSha, force: true }),
      encoding: "utf8",
    }
  );

  console.log(`\n✓ 已推送：${BRANCH} → ${newSha}`);
  console.log(`  本地 sha ${localSha}（内容一致，sha 因重建而不同）`);

  // 让本地对齐远程
  console.log("\n同步本地引用…");
  try {
    sh(`git fetch origin ${BRANCH}`);
    sh(`git reset --soft origin/${BRANCH}`);
    console.log("✓ 本地已对齐（保留工作树）");
  } catch (e) {
    console.log("! 本地同步失败，可手动 git fetch 后 reset");
  }
}

main().catch((e) => {
  console.error("推送失败：", e.message);
  process.exit(1);
});
