# 编码链路真机验证产物

本目录保存「WGC 纹理 → ffmpeg 编码」保底方案的实际验证证据。

## 内容

| 文件 | 说明 |
| --- | --- |
| `frame-000.png` | 生成视频的第 0 帧 |
| `frame-045.png` | 第 45 帧 |
| `pipeline-smoke.mp4` | **不随仓库分发**（2 MB），本地运行下方命令重新生成 |

## 复现方式

```bash
cd engine
cargo run -p gm-engine --example pipeline_smoke
```

输出位置：`%TEMP%\gm-pipeline-smoke.mp4`

## 本次验证记录

```
✓ ffmpeg：.../tools/ffmpeg/ffmpeg.exe
✓ 编码器：NVIDIA NVENC（硬件：true）
配置：1280×720 @ 30fps，3 秒（90 帧）
✓ 已写入 90 帧 / 316.4 MB（耗时 1.91s，约 47 fps）
✓ 管道正常结束（退出码 0，耗时 70ms）

ffprobe：
  codec_name=h264
  width=1280
  height=720
  pix_fmt=yuv420p
  nb_frames=90
  duration=3.000000
  size=2101331
```

## 画面内容说明了什么

测试帧是**程序生成的已知图案**，因此可以反推编码是否失真：

- 背景：水平渐变（红 → 蓝），用于检查 BGR 通道顺序有没有搞反
  - 若 RGB 反了，渐变方向或颜色会明显不对
- 色块：80×80 橙色方块，每帧右移 4 像素
  - 第 0 帧在 x≈0，第 45 帧在 x≈180
  - **Δ = 45 帧 × 4 像素 = 180 像素**，与截图完全吻合

这说明：
1. 帧没有被丢弃或重复（否则位移量对不上）
2. 行距处理正确（否则画面会倾斜成斜杠）
3. 通道顺序正确（否则渐变与橙色都会偏色）

## 未覆盖的部分

本验证使用**合成帧**，因此不覆盖：

- WGC 纹理读回后的字节是否与真实屏幕一致
- 捕获权限（`E_ACCESSDENIED` 环境问题）

那两项需要真实桌面会话，用 `gm record` 实测：

```bash
cargo run -p gm-cli --features wgc -- record --seconds 5
```
