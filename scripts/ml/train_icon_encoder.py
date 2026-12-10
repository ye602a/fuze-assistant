"""Train a zero-shot augment icon metric encoder on RTX 4090 and export static FP16 ONNX.

Design borrows FPW's `export_ai_models.py` static-shape ONNX folding + FP16 conversion
(including ONNX Resize FP32 Cast compatibility and SHA-256 pinning) so the exported model
runs deterministically on Windows DirectML or CPU without dynamic-shape stalls.

Usage (on remote 4090 machine):
    python train_icon_encoder.py --icons-dir ./augment_icons --out-dir ./out --epochs 40
"""
from __future__ import annotations

import argparse
import hashlib
import json
import math
import random
import time
from pathlib import Path

import numpy as np
import torch
import torch.nn as nn
import torch.nn.functional as F
from PIL import Image, ImageEnhance, ImageFilter
from torch.utils.data import DataLoader, Dataset


INPUT_SIZE = 64
EMBED_DIM = 64


class DepthwiseSeparableBlock(nn.Module):
    def __init__(self, in_ch: int, out_ch: int, stride: int = 1) -> None:
        super().__init__()
        self.dw = nn.Conv2d(in_ch, in_ch, 3, stride=stride, padding=1, groups=in_ch, bias=False)
        self.bn1 = nn.BatchNorm2d(in_ch)
        self.pw = nn.Conv2d(in_ch, out_ch, 1, bias=False)
        self.bn2 = nn.BatchNorm2d(out_ch)
        self.act = nn.ReLU6(inplace=True)

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        x = self.act(self.bn1(self.dw(x)))
        return self.act(self.bn2(self.pw(x)))


class AugmentIconEncoder(nn.Module):
    """Compact <1.2MB CNN mapping 64x64 RGB card icons to L2-normalized 64-d embeddings."""

    def __init__(self, embed_dim: int = EMBED_DIM) -> None:
        super().__init__()
        self.stem = nn.Sequential(
            nn.Conv2d(3, 24, 3, stride=2, padding=1, bias=False),  # 32x32
            nn.BatchNorm2d(24),
            nn.ReLU6(inplace=True),
        )
        self.blocks = nn.Sequential(
            DepthwiseSeparableBlock(24, 48, stride=2),   # 16x16
            DepthwiseSeparableBlock(48, 48, stride=1),
            DepthwiseSeparableBlock(48, 96, stride=2),   # 8x8
            DepthwiseSeparableBlock(96, 96, stride=1),
            DepthwiseSeparableBlock(96, 160, stride=2),  # 4x4
            DepthwiseSeparableBlock(160, 192, stride=1),
        )
        self.head = nn.Linear(192, embed_dim, bias=False)

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        feat = self.blocks(self.stem(x))
        pooled = feat.mean(dim=(2, 3))
        emb = self.head(pooled)
        return F.normalize(emb, p=2, dim=1)


class ArcMarginHead(nn.Module):
    def __init__(self, embed_dim: int, num_classes: int, scale: float = 24.0, margin: float = 0.35) -> None:
        super().__init__()
        self.weight = nn.Parameter(torch.empty(num_classes, embed_dim))
        nn.init.xavier_uniform_(self.weight)
        self.scale = scale
        self.cos_m = math.cos(margin)
        self.sin_m = math.sin(margin)
        self.th = math.cos(math.pi - margin)
        self.mm = math.sin(math.pi - margin) * margin

    def forward(self, emb: torch.Tensor, labels: torch.Tensor) -> torch.Tensor:
        cosine = F.linear(emb, F.normalize(self.weight, p=2, dim=1)).clamp(-1.0 + 1e-6, 1.0 - 1e-6)
        sine = torch.sqrt((1.0 - cosine * cosine).clamp(min=1e-6))
        phi = cosine * self.cos_m - sine * self.sin_m
        phi = torch.where(cosine > self.th, phi, cosine - self.mm)
        one_hot = F.one_hot(labels, num_classes=self.weight.size(0)).to(cosine.dtype)
        logits = one_hot * phi + (1.0 - one_hot) * cosine
        return logits * self.scale


def synthesize_game_vfx(img: Image.Image, rng: random.Random) -> Image.Image:
    """Simulate LOL Hextech ARAM in-game rendering variations on a clean icon."""
    out = img.copy()

    # 1. Subpixel scale & 1-3px spatial crop jitter (simulating 1080p/1440p/4K ROI drift).
    w, h = out.size
    pad = rng.randint(0, max(1, w // 14))
    dx = rng.randint(-pad, pad)
    dy = rng.randint(-pad, pad)
    out = out.transform(
        (w, h),
        Image.Transform.AFFINE,
        (1.0 + rng.uniform(-0.06, 0.06), 0.0, dx, 0.0, 1.0 + rng.uniform(-0.06, 0.06), dy),
        resample=Image.Resampling.BILINEAR,
    )

    # 2. Brightness / hover highlight / HDR gamma & contrast shift.
    out = ImageEnhance.Brightness(out).enhance(rng.uniform(0.62, 1.45))
    out = ImageEnhance.Contrast(out).enhance(rng.uniform(0.75, 1.35))
    out = ImageEnhance.Color(out).enhance(rng.uniform(0.75, 1.25))

    # 3. Occasional blur (GPU scaling / motion) or sharpening.
    if rng.random() < 0.35:
        out = out.filter(ImageFilter.GaussianBlur(radius=rng.uniform(0.3, 1.2)))

    out = out.resize((INPUT_SIZE, INPUT_SIZE), Image.Resampling.BILINEAR)
    arr = np.asarray(out, dtype=np.float32)

    # 4. Simulated shimmer / prismatic border glow / faint vignette.
    if rng.random() < 0.6:
        yy, xx = np.mgrid[0:INPUT_SIZE, 0:INPUT_SIZE].astype(np.float32) / INPUT_SIZE
        cx, cy = rng.uniform(0.2, 0.8), rng.uniform(0.2, 0.8)
        glow = np.exp(-((xx - cx) ** 2 + (yy - cy) ** 2) / rng.uniform(0.06, 0.25))
        tint = np.array([rng.uniform(0.6, 1.0), rng.uniform(0.6, 1.0), rng.uniform(0.5, 1.0)], dtype=np.float32)
        arr = arr + glow[:, :, None] * tint * rng.uniform(15.0, 55.0)

    # 5. Mild sensor/DXGI compression noise.
    if rng.random() < 0.5:
        arr = arr + np.random.normal(0.0, rng.uniform(1.5, 6.0), arr.shape).astype(np.float32)

    # 6. Occasional small HUD/cursor occlusion box (10%-22% area).
    if rng.random() < 0.25:
        ow = rng.randint(6, 16)
        oh = rng.randint(6, 16)
        ox = rng.randint(0, INPUT_SIZE - ow)
        oy = rng.randint(0, INPUT_SIZE - oh)
        arr[oy : oy + oh, ox : ox + ow] = rng.uniform(0.0, 80.0)

    arr = np.clip(arr, 0.0, 255.0).astype(np.uint8)
    return Image.fromarray(arr, mode="RGB")


class SyntheticAugmentDataset(Dataset):
    def __init__(self, icon_paths: list[Path], samples_per_class: int, seed: int = 42) -> None:
        self.images = [Image.open(p).convert("RGB").resize((96, 96), Image.Resampling.BICUBIC) for p in icon_paths]
        self.samples_per_class = samples_per_class
        self.base_seed = seed

    def __len__(self) -> int:
        return len(self.images) * self.samples_per_class

    def __getitem__(self, index: int) -> tuple[torch.Tensor, int]:
        cls = index // self.samples_per_class
        rng = random.Random(self.base_seed + index * 1009 + random.randint(0, 999999))
        img = synthesize_game_vfx(self.images[cls], rng)
        tensor = torch.from_numpy(np.asarray(img, dtype=np.float32)).permute(2, 0, 1) / 255.0
        return tensor, cls


def export_static_fp16_onnx(model: nn.Module, out_path: Path) -> str:
    """Export static [1, 3, 64, 64] FP16 ONNX using FPW's folding & verification pattern."""
    import onnx
    from onnx import TensorProto as T, numpy_helper

    model_cpu = model.eval().cpu()
    dummy = torch.zeros(1, 3, INPUT_SIZE, INPUT_SIZE, dtype=torch.float32)
    fp32_path = out_path.with_suffix(".fp32.onnx")
    with torch.inference_mode():
        torch.onnx.export(
            model_cpu,
            dummy,
            fp32_path,
            input_names=["icon_rgb"],
            output_names=["embedding"],
            opset_version=17,
            do_constant_folding=True,
        )

    graph_model = onnx.load(fp32_path)
    try:
        import onnxsim

        simplified, ok = onnxsim.simplify(graph_model, check_n=0, perform_optimization=True)
        if ok:
            graph_model = simplified
    except ImportError:
        pass

    # Convert weights & I/O to FP16 for compact bundle & fast DirectML execution.
    g = graph_model.graph
    for item in [*g.input, *g.output, *g.value_info]:
        if item.type.tensor_type.elem_type == T.FLOAT:
            item.type.tensor_type.elem_type = T.FLOAT16
    for init in g.initializer:
        if init.data_type == T.FLOAT:
            init.CopyFrom(numpy_helper.from_array(numpy_helper.to_array(init).astype(np.float16), name=init.name))
    del g.value_info[:]
    onnx.checker.check_model(graph_model)
    onnx.save(graph_model, out_path)
    fp32_path.unlink(missing_ok=True)
    return hashlib.sha256(out_path.read_bytes()).hexdigest()


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--icons-dir", type=Path, required=True, help="Directory with clean augment PNG/WebP icons")
    parser.add_argument("--out-dir", type=Path, required=True)
    parser.add_argument("--epochs", type=int, default=40)
    parser.add_argument("--samples-per-class", type=int, default=64)
    parser.add_argument("--batch-size", type=int, default=256)
    parser.add_argument("--lr", type=float, default=3e-3)
    args = parser.parse_args()

    icon_paths = sorted(p for p in args.icons_dir.iterdir() if p.suffix.lower() in {".png", ".webp", ".jpg"})
    if len(icon_paths) < 2:
        raise SystemExit(f"Need at least 2 augment icons in {args.icons_dir}")

    device = torch.device("cuda" if torch.cuda.is_available() else "cpu")
    print(f"Training on {device} with {len(icon_paths)} augment icons...")

    dataset = SyntheticAugmentDataset(icon_paths, samples_per_class=args.samples_per_class)
    loader = DataLoader(dataset, batch_size=args.batch_size, shuffle=True, num_workers=4, pin_memory=(device.type == "cuda"))

    encoder = AugmentIconEncoder(EMBED_DIM).to(device)
    head = ArcMarginHead(EMBED_DIM, len(icon_paths)).to(device)
    optimizer = torch.optim.AdamW(list(encoder.parameters()) + list(head.parameters()), lr=args.lr, weight_decay=1e-4)
    scheduler = torch.optim.lr_scheduler.CosineAnnealingLR(optimizer, T_max=args.epochs)
    scaler = torch.amp.GradScaler("cuda", enabled=(device.type == "cuda"))

    started = time.time()
    for epoch in range(1, args.epochs + 1):
        encoder.train()
        head.train()
        total_loss = 0.0
        correct = 0
        total = 0
        for imgs, labels in loader:
            imgs = imgs.to(device, non_blocking=True)
            labels = labels.to(device, non_blocking=True)
            optimizer.zero_grad(set_to_none=True)
            with torch.amp.autocast("cuda", enabled=(device.type == "cuda")):
                emb = encoder(imgs)
                logits = head(emb, labels)
                loss = F.cross_entropy(logits, labels)
            scaler.scale(loss).backward()
            scaler.step(optimizer)
            scaler.update()
            total_loss += loss.item() * labels.size(0)
            correct += (logits.argmax(dim=1) == labels).sum().item()
            total += labels.size(0)
        scheduler.step()
        if epoch == 1 or epoch % 5 == 0 or epoch == args.epochs:
            print(f"Epoch {epoch:02d}/{args.epochs} | loss={total_loss/total:.4f} | acc={correct/total*100:.2f}%")

    args.out_dir.mkdir(parents=True, exist_ok=True)
    onnx_path = args.out_dir / "augment_icon_encoder_fp16.onnx"
    sha = export_static_fp16_onnx(encoder, onnx_path)

    # Precompute clean reference embedding bank (zero-shot compatible with future augments!).
    encoder.eval()
    bank = {}
    with torch.inference_mode():
        for p in icon_paths:
            img = Image.open(p).convert("RGB").resize((INPUT_SIZE, INPUT_SIZE), Image.Resampling.BILINEAR)
            t = torch.from_numpy(np.asarray(img, dtype=np.float32)).permute(2, 0, 1).unsqueeze(0).to(device) / 255.0
            bank[p.stem] = encoder(t).squeeze(0).cpu().tolist()

    manifest = {
        "model": onnx_path.name,
        "sha256": sha,
        "size_bytes": onnx_path.stat().st_size,
        "input_shape": [1, 3, INPUT_SIZE, INPUT_SIZE],
        "embed_dim": EMBED_DIM,
        "num_icons": len(icon_paths),
        "train_seconds": round(time.time() - started, 1),
    }
    (args.out_dir / "manifest.json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")
    (args.out_dir / "icon_embeddings.json").write_text(json.dumps(bank), encoding="utf-8")
    print("Export complete:", json.dumps(manifest, indent=2))


if __name__ == "__main__":
    main()
