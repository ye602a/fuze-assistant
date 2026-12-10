# FUZE 远端 RTX 4090 视觉模型训练指南

本目录存放用于远端 RTX 4090 离线训练与导出静态 ONNX 的脚本（借鉴 FPW `export_ai_models.py` 的静态图折叠、FP16 量化与 SHA-256 校验规范）。

## 1. 方案 A1：零样本海克斯图标度量学习编码器 (`train_icon_encoder.py`)

- **输入**：`[1, 3, 64, 64]` FP16 RGB 图标裁剪
- **输出**：`[1, 64]` L2 归一化特征向量（体积 < 1.2 MB）
- **核心优势**：
  - 模拟游戏内悬停高亮、HDR 伽马偏移、发光粒子、1–3px 抖动与局部 HUD 遮挡；
  - 新版本新增海克斯符文无需重训，仅需前向推理一次即可入库；
  - 可与 `fuze-ocr::icon_fingerprint`（dHash + 12×12 亮度 + FPW 4×4 YCbCr 色度门控）组成两级超低延迟识别。

## 2. 远端 SSH 调度命令

```pwsh
# 1) 验证非交互式免密 SSH 连通性
ssh -o BatchMode=yes 4090 "nvidia-smi --query-gpu=name,memory.free --format=csv,noheader"

# 2) 同步训练脚本与离线图标到远端工作区（示例）
scp scripts/ml/train_icon_encoder.py 4090:/data/fuze-ml/
# 在 4090 上运行训练（约 3~5 分钟完成 40 epochs）
ssh -o BatchMode=yes 4090 "cd /data/fuze-ml && python3 train_icon_encoder.py --icons-dir ./augment_icons --out-dir ./out --epochs 40"

# 3) 拉回产物
scp 4090:/data/fuze-ml/out/augment_icon_encoder_fp16.onnx 4090:/data/fuze-ml/out/manifest.json ./out/
```

> **Windows OpenSSH 常见免密排查提示**：若远端 `4090` 是 Windows 主机且 `admin` 属于 `Administrators` 组，OpenSSH 默认读取 `C:\ProgramData\ssh\administrators_authorized_keys`（并要求关闭继承、仅允许 `SYSTEM` 与 `Administrators` 权限），而非 `C:\Users\admin\.ssh\authorized_keys`。
