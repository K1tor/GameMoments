# 无法直连 github.com 时的推送方法

## 现象

本机 `github.com:443` 间歇性 `Connection reset` / `Could not connect`，
但 `api.github.com` 正常。`git push` 会失败，`gh api` 可用。

## 验证

```bash
node -e "fetch('https://api.github.com/repos/K1tor/GameMoments').then(r=>console.log('api:',r.status))"
# → api: 200

curl -I https://github.com  # 或 git push → 失败
```

## 方法：走 Git Data API

```bash
node tools/push-via-api.mjs
```

脚本做的事：

1. 校验远程 HEAD == 本地父提交（防止覆盖他人提交）
2. 逐个文件上传 blob（`POST /git/blobs`，base64）
3. 用 `base_tree` + 新 blob 创建 tree（`POST /git/trees`）
4. 建 commit（`POST /git/commits`）
5. 更新引用（`PATCH /git/refs/heads/main`，force）

## 注意

- **commit sha 会变**（API 重建的 commit 时间戳等与本地不同），
  但 **tree sha 相同**，即文件内容逐字节一致。可用 `git rev-parse HEAD^{tree}`
  与 `gh api .../git/commits/<sha> --jq .tree.sha` 对比验证。
- 只适合少量文件的提交。大提交（几十个文件）会很慢，也容易碰 API 速率限制。
- 网络恢复后建议用正常 `git push`，保持本地与远程 sha 一致。

## 网络恢复后的对齐

若本地与远程 sha 不同但 tree 相同，网络恢复后：

```bash
git fetch origin
git reset --hard origin/main   # 会丢本地 commit 对象，但工作树内容不变
```
