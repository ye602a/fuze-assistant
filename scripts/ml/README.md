# FUZE 远端 RTX 4090（Windows）视觉模型训练指南

本目录存放用于远端 RTX 4090（`DESKTOP-5LAKH5J`，Windows + PowerShell + `uv`）离线训练与导出静态 ONNX 的脚本，严格遵循隔离与存储规范：

- **远端项目目录**：`G:\fuze-ml\`（禁止写入 `C:` 盘，严禁修改 `G:\Agent\FPW\`、`G:\Agent\emulora\` 等其他项目）
- **Python / 包管理**：统一使用 `G:\Agent\tools\bin\uv.exe`（内置 Python 3.12）在 `G:\fuze-ml\.venv` 独立建环
- **共享模型缓存**：`HF_HOME=G:\Agent\hf-cache\huggingface`
- **防断连执行**：超过 2 分钟任务一律使用 `Start-Process` 后台运行，并将 stdout/stderr 重定向至 `G:\fuze-ml\logs\`

## 1. 方案 A1：零样本海克斯图标度量学习编码器 (`train_icon_encoder.py`)

- **输入**：`[1, 3, 64, 64]` FP16 RGB 图标裁剪
- **输出**：`[1, 64]` L2 归一化特征向量（体积 < 1.2 MB）
- **特性**：
  - 模拟游戏内悬停高亮、HDR 伽马偏移、发光粒子、1–3px 抖动与局部 HUD 遮挡；
  - 新版本新增海克斯符文无需重训，仅需前向推理一次即可入库；
  - 可与 `fuze-ocr::icon_fingerprint`（dHash + 12×12 亮度 + FPW 4×4 YCbCr 色度门控）组成两级超低延迟识别。

## 2. 远端 Windows OpenSSH 调度命令（本地 `pwsh` 执行）

```pwsh
# 1) 验证非交互式免密 SSH 与 GPU 状态
ssh -o BatchMode=yes 4090 "nvidia-smi --query-gpu=name,memory.total,memory.free --format=csv,noheader"

# 2) 初始化远端 G:\fuze-ml 目录并同步脚本
$initScript = @'
New-Item -ItemType Directory -Force -Path G:\fuze-ml\logs, G:\fuze-ml\augment_icons, G:\fuze-ml\out | Out-Null
Write-Output "READY: G:\fuze-ml"
'@
$b64 = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($initScript))
ssh -o BatchMode=yes 4090 "powershell -NoProfile -EncodedCommand $b64"
scp scripts/ml/train_icon_encoder.py 4090:G:/fuze-ml/train_icon_encoder.py

# 3) 使用 uv 创建独立 .venv 并安装依赖（仅首次），随后后台 Start-Process 启动训练
$trainScript = @'
$env:HF_HOME = "G:\Agent\hf-cache\huggingface"
$env:UV_CACHE_DIR = "G:\fuze-ml\.uv-cache"
Set-Location G:\fuze-ml
if (-not (Test-Path G:\fuze-ml\.venv\Scripts\python.exe)) {
    & G:\Agent\tools\bin\uv.exe venv --python 3.12 G:\fuze-ml\.venv
    & G:\Agent\tools\bin\uv.exe pip install --python G:\fuze-ml\.venv\Scripts\python.exe torch torchvision --index-url https://download.pytorch.org/whl/cu124
    & G:\Agent\tools\bin\uv.exe pip install --python G:\fuze-ml\.venv\Scripts\python.exe pillow numpy onnx onnxsim
}
$p = Start-Process -FilePath G:\fuze-ml\.venv\Scripts\python.exe `
    -ArgumentList "G:\fuze-ml\train_icon_encoder.py --icons-dir G:\fuze-ml\augment_icons --out-dir G:\fuze-ml\out --epochs 40" `
    -WorkingDirectory G:\fuze-ml `
    -RedirectStandardOutput G:\fuze-ml\logs\train_stdout.log `
    -RedirectStandardError G:\fuze-ml\logs\train_stderr.log `
    -PassThru
Write-Output ("STARTED PID=" + $p.Id)
'@
$b64Train = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($trainScript))
ssh -o BatchMode=yes 4090 "powershell -NoProfile -EncodedCommand $b64Train"
```
