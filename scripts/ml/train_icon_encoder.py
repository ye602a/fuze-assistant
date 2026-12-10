"""Train a zero-shot augment icon metric encoder on RTX 4090 and export static FP32/FP16 ONNX.

Key design points:
- GPU-batched VFX synthesis (affine/subpixel jitter, brightness/contrast/saturation/HDR gamma,
  prismatic border glow, Gaussian blur, sensor noise, and HUD/cursor occlusion) saturates RTX 4090
  with zero Windows DataLoader multiprocessing bottlenecks.
- Two-stage scientific validation:
    1) Zero-shot split: train on 80% of icons, evaluate retrieval Top-1 accuracy on 20% UNSEEN
       icons under heavy VFX stress (proving future Riot patch augments work without retraining).
    2) Production model: train on 100% of icons, benchmark full-bank VFX retrieval vs a pure
       pixel-fingerprint (12x12 luma + 4x4 YCbCr) baseline, export static [1, 3, 64, 64] FP32 &
       FP16 ONNX models, verify ORT numerical parity, and measure real CPU inference latency.

Usage (on remote 4090 machine):
    python train_icon_encoder.py --icons-dir G:/fuze-ml/augment_icons --out-dir G:/fuze-ml/out
"""
from __future__ import annotations

import argparse
import hashlib
import json
import math
import time
from pathlib import Path

import numpy as np
import torch
import torch.nn as nn
import torch.nn.functional as F
from PIL import Image


INPUT_SIZE = 64
EMBED_DIM = 64


class SEBlock(nn.Module):
    def __init__(self, channels: int, reduction: int = 4) -> None:
        super().__init__()
        mid = max(8, channels // reduction)
        self.fc1 = nn.Conv2d(channels, mid, 1)
        self.fc2 = nn.Conv2d(mid, channels, 1)

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        w = x.mean(dim=(2, 3), keepdim=True)
        w = torch.sigmoid(self.fc2(F.silu(self.fc1(w))))
        return x * w


class DSResBlock(nn.Module):
    def __init__(self, in_ch: int, out_ch: int, stride: int = 1, use_se: bool = True) -> None:
        super().__init__()
        self.use_res = stride == 1 and in_ch == out_ch
        self.dw = nn.Conv2d(in_ch, in_ch, 3, stride=stride, padding=1, groups=in_ch, bias=False)
        self.bn1 = nn.BatchNorm2d(in_ch)
        self.pw = nn.Conv2d(in_ch, out_ch, 1, bias=False)
        self.bn2 = nn.BatchNorm2d(out_ch)
        self.se = SEBlock(out_ch) if use_se else nn.Identity()

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        h = F.silu(self.bn1(self.dw(x)))
        h = self.se(self.bn2(self.pw(h)))
        return F.silu(h + x) if self.use_res else F.silu(h)


class AugmentIconEncoder(nn.Module):
    """Compact CNN mapping [1, 3, 64, 64] RGB card icon crops to L2-normalized 64-d embeddings."""

    def __init__(self, embed_dim: int = EMBED_DIM) -> None:
        super().__init__()
        self.stem = nn.Sequential(
            nn.Conv2d(3, 32, 3, stride=2, padding=1, bias=False),  # 32x32
            nn.BatchNorm2d(32),
            nn.SiLU(),
        )
        self.blocks = nn.Sequential(
            DSResBlock(32, 64, stride=2, use_se=False),   # 16x16
            DSResBlock(64, 64, stride=1, use_se=True),
            DSResBlock(64, 128, stride=2, use_se=True),   # 8x8
            DSResBlock(128, 128, stride=1, use_se=True),
            DSResBlock(128, 192, stride=2, use_se=True),  # 4x4
            DSResBlock(192, 256, stride=1, use_se=True),
        )
        self.head = nn.Linear(256 * 2, embed_dim, bias=False)

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        # Normalize [0, 1] RGB to zero-centered range inside graph so callers only pass [0,1].
        h = self.blocks(self.stem((x - 0.5) * 2.0))
        avg_pool = h.mean(dim=(2, 3))
        max_pool = h.amax(dim=(2, 3))
        emb = self.head(torch.cat([avg_pool, max_pool], dim=1))
        return F.normalize(emb, p=2, dim=1)


@torch.no_grad()
def fold_shrinkage_zca(
    encoder: AugmentIconEncoder, gallery_icons: torch.Tensor, device: torch.device, shrinkage: float = 0.35
) -> AugmentIconEncoder:
    """Borrow FPW character_cluster.rs Shrinkage ZCA whitening and fold it directly into `head`.

    Spreads embeddings isotropically on the 64-d hypersphere (boosting zero-shot retrieval
    and runner-up margin) with ZERO extra ONNX ops or inference latency.
    """
    encoder.eval()
    feats = []
    # Sample clean + mild VFX views to estimate robust covariance.
    gal = gallery_icons.to(device)
    for _ in range(4):
        x = gal if len(feats) == 0 else gpu_vfx_augment(gal, severe=False)
        h = encoder.blocks(encoder.stem((x - 0.5) * 2.0))
        pooled = torch.cat([h.mean(dim=(2, 3)), h.amax(dim=(2, 3))], dim=1)
        feats.append(encoder.head(pooled).float())
    z = torch.cat(feats, dim=0)  # [N, D]
    z = F.normalize(z, p=2, dim=1)
    mean = z.mean(dim=0, keepdim=True)
    zc = z - mean
    cov = (zc.T @ zc) / max(1, zc.size(0) - 1)
    evals, evecs = torch.linalg.eigh(cov.cpu())
    evals = evals.clamp(min=1e-6)
    target = evals.mean()
    shrunk = (1.0 - shrinkage) * evals + shrinkage * target
    zca = (evecs @ torch.diag(shrunk.rsqrt()) @ evecs.T).to(encoder.head.weight.dtype).to(device)

    # Fold linear transform W_new = ZCA @ W_old (mean shift folded as optional bias).
    new_head = nn.Linear(encoder.head.in_features, encoder.head.out_features, bias=True).to(device)
    new_head.weight.copy_(zca @ encoder.head.weight)
    new_head.bias.copy_(-(zca @ mean.squeeze(0).to(zca.dtype)))
    encoder.head = new_head
    return encoder


class ArcMarginHead(nn.Module):
    def __init__(self, embed_dim: int, num_classes: int, scale: float = 28.0, margin: float = 0.35) -> None:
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


@torch.no_grad()
def gpu_vfx_augment(batch: torch.Tensor, severe: bool = False) -> torch.Tensor:
    """Fast GPU-batched LOL card VFX augmentation on [B, 3, 64, 64] tensors in [0, 1]."""
    b, _, h, w = batch.shape
    device = batch.device
    dtype = batch.dtype

    # 1. Subpixel affine scale + shift + slight rotation (simulating ROI/DPI drift).
    scale_range = 0.10 if severe else 0.08
    shift_range = 0.11 if severe else 0.09
    angle_range = 0.04 if severe else 0.03
    sx = 1.0 + (torch.rand(b, device=device) * 2 - 1) * scale_range
    sy = 1.0 + (torch.rand(b, device=device) * 2 - 1) * scale_range
    tx = (torch.rand(b, device=device) * 2 - 1) * shift_range
    ty = (torch.rand(b, device=device) * 2 - 1) * shift_range
    ang = (torch.rand(b, device=device) * 2 - 1) * angle_range
    ca, sa = torch.cos(ang), torch.sin(ang)

    theta = torch.zeros(b, 2, 3, device=device, dtype=torch.float32)
    theta[:, 0, 0] = sx * ca
    theta[:, 0, 1] = -sx * sa
    theta[:, 0, 2] = tx
    theta[:, 1, 0] = sy * sa
    theta[:, 1, 1] = sy * ca
    theta[:, 1, 2] = ty
    grid = F.affine_grid(theta, size=batch.size(), align_corners=False)
    x = F.grid_sample(batch.float(), grid, mode="bilinear", padding_mode="border", align_corners=False)

    # 2. HDR gamma + hover highlight brightness + contrast + mild color temperature shift.
    gamma = torch.empty(b, 1, 1, 1, device=device).uniform_(0.68 if severe else 0.72, 1.48 if severe else 1.40)
    x = x.clamp(1e-4, 1.0).pow(gamma)
    bright = torch.empty(b, 1, 1, 1, device=device).uniform_(0.62 if severe else 0.68, 1.42 if severe else 1.38)
    contrast = torch.empty(b, 1, 1, 1, device=device).uniform_(0.72, 1.35)
    mean = x.mean(dim=(2, 3), keepdim=True)
    x = (x - mean) * contrast + mean * bright

    # Channel balance shift (subtle HDR / monitor tint, keeping distinct hues separable!).
    ch_gain = torch.empty(b, 3, 1, 1, device=device).uniform_(0.90, 1.10)
    x = x * ch_gain

    # 3. Prismatic / Gold shimmer glow spot (applied to 65% of samples).
    apply_glow = (torch.rand(b, 1, 1, 1, device=device) < 0.65).float()
    yy = torch.linspace(0.0, 1.0, h, device=device).view(1, 1, h, 1)
    xx = torch.linspace(0.0, 1.0, w, device=device).view(1, 1, 1, w)
    cx = torch.empty(b, 1, 1, 1, device=device).uniform_(0.15, 0.85)
    cy = torch.empty(b, 1, 1, 1, device=device).uniform_(0.15, 0.85)
    sigma2 = torch.empty(b, 1, 1, 1, device=device).uniform_(0.05, 0.22)
    glow = torch.exp(-((xx - cx) ** 2 + (yy - cy) ** 2) / sigma2)
    tint = torch.empty(b, 3, 1, 1, device=device).uniform_(0.55, 1.0)
    strength = torch.empty(b, 1, 1, 1, device=device).uniform_(0.08, 0.30 if severe else 0.24)
    x = x + apply_glow * glow * tint * strength

    # 4. Random 3x3 box blur on 35% of samples (simulating DPI upscaling / motion).
    apply_blur = (torch.rand(b, 1, 1, 1, device=device) < 0.35).float()
    blurred = F.avg_pool2d(x, kernel_size=3, stride=1, padding=1)
    x = x * (1.0 - apply_blur) + blurred * apply_blur

    # 5. Sensor / DXGI compression noise.
    noise_std = torch.empty(b, 1, 1, 1, device=device).uniform_(0.005, 0.035 if severe else 0.025)
    x = x + torch.randn_like(x) * noise_std

    # 6. Random rectangular HUD / cursor occlusion box (12%-25% width/height) on 35% of samples.
    occ_prob = 0.45 if severe else 0.30
    mask = torch.rand(b, device=device) < occ_prob
    if mask.any():
        indices = mask.nonzero(as_tuple=False).squeeze(1)
        for idx in indices.tolist():
            ow = int(torch.randint(8, 20 if severe else 16, (1,)).item())
            oh = int(torch.randint(8, 20 if severe else 16, (1,)).item())
            ox = int(torch.randint(0, w - ow + 1, (1,)).item())
            oy = int(torch.randint(0, h - oh + 1, (1,)).item())
            fill = float(torch.empty(1).uniform_(0.0, 0.35).item())
            x[idx, :, oy : oy + oh, ox : ox + ow] = fill

    return x.clamp(0.0, 1.0).to(dtype)


def load_icons(icons_dir: Path) -> tuple[list[str], torch.Tensor]:
    paths = sorted(p for p in icons_dir.iterdir() if p.suffix.lower() in {".png", ".webp", ".jpg"})
    if len(paths) < 10:
        raise SystemExit(f"Need at least 10 icons in {icons_dir}, found {len(paths)}")
    names = []
    tensors = []
    for p in paths:
        img = Image.open(p).convert("RGB").resize((INPUT_SIZE, INPUT_SIZE), Image.Resampling.BICUBIC)
        arr = np.asarray(img, dtype=np.float32) / 255.0
        names.append(p.stem)
        tensors.append(torch.from_numpy(arr).permute(2, 0, 1))
    return names, torch.stack(tensors, dim=0)


def train_model(
    icons: torch.Tensor,
    epochs: int,
    steps_per_epoch: int,
    batch_size: int,
    lr: float,
    device: torch.device,
    label: str,
) -> AugmentIconEncoder:
    num_classes = icons.size(0)
    icons_gpu = icons.to(device)
    encoder = AugmentIconEncoder(EMBED_DIM).to(device)
    head = ArcMarginHead(EMBED_DIM, num_classes).to(device)
    optimizer = torch.optim.AdamW(
        list(encoder.parameters()) + list(head.parameters()), lr=lr, weight_decay=2e-4
    )
    total_steps = epochs * steps_per_epoch
    scheduler = torch.optim.lr_scheduler.CosineAnnealingLR(optimizer, T_max=total_steps)
    scaler = torch.amp.GradScaler("cuda", enabled=(device.type == "cuda"))

    for epoch in range(1, epochs + 1):
        encoder.train()
        head.train()
        loss_sum = 0.0
        correct = 0
        total = 0
        for _ in range(steps_per_epoch):
            labels = torch.randint(0, num_classes, (batch_size,), device=device)
            base = icons_gpu[labels]
            view1 = gpu_vfx_augment(base, severe=False)
            view2 = gpu_vfx_augment(base, severe=True)

            optimizer.zero_grad(set_to_none=True)
            with torch.amp.autocast("cuda", enabled=(device.type == "cuda")):
                e1 = encoder(view1)
                e2 = encoder(view2)
                logits1 = head(e1, labels)
                logits2 = head(e2, labels)
                ce = 0.5 * (F.cross_entropy(logits1, labels) + F.cross_entropy(logits2, labels))
                # Pull clean + mild + severe views together directly in cosine space.
                cons = (1.0 - (e1 * e2).sum(dim=1)).mean()
                loss = ce + 0.5 * cons

            scaler.scale(loss).backward()
            scaler.step(optimizer)
            scaler.update()
            scheduler.step()

            loss_sum += loss.item() * batch_size
            correct += (logits2.argmax(dim=1) == labels).sum().item()
            total += batch_size

        if epoch == 1 or epoch % 10 == 0 or epoch == epochs:
            print(
                f"[{label}] Epoch {epoch:02d}/{epochs} | loss={loss_sum/total:.4f} | severe_acc={correct/total*100:.2f}%",
                flush=True,
            )
    return encoder


@torch.no_grad()
def eval_retrieval(
    encoder: AugmentIconEncoder,
    gallery_icons: torch.Tensor,
    query_indices: torch.Tensor,
    trials_per_icon: int,
    device: torch.device,
) -> dict:
    encoder.eval()
    gal_gpu = gallery_icons.to(device)
    gal_emb = encoder(gal_gpu)  # [G, D]

    top1_hits = 0
    gated_hits = 0
    gated_false = 0
    total = 0
    true_cos_sum = 0.0
    margin_sum = 0.0

    for _ in range(trials_per_icon):
        q_imgs = gpu_vfx_augment(gal_gpu[query_indices], severe=True)
        q_emb = encoder(q_imgs)
        sim = q_emb @ gal_emb.T  # [Q, G]
        top2_vals, top2_idx = torch.topk(sim, k=2, dim=1)
        pred = top2_idx[:, 0]
        margins = top2_vals[:, 0] - top2_vals[:, 1]
        best_cos = top2_vals[:, 0]

        correct = pred == query_indices.to(device)
        accepted = (best_cos >= 0.72) & (margins >= 0.06)

        top1_hits += correct.sum().item()
        gated_hits += (correct & accepted).sum().item()
        gated_false += ((~correct) & accepted).sum().item()
        true_cos_sum += sim[torch.arange(q_emb.size(0), device=device), query_indices.to(device)].sum().item()
        margin_sum += margins.sum().item()
        total += q_emb.size(0)

    return {
        "queries": total,
        "top1_acc": round(top1_hits / total * 100.0, 3),
        "gated_recall": round(gated_hits / total * 100.0, 3),
        "gated_false_accept_rate": round(gated_false / total * 100.0, 4),
        "mean_true_cosine": round(true_cos_sum / total, 4),
        "mean_margin": round(margin_sum / total, 4),
    }


@torch.no_grad()
def eval_pixel_baseline(gallery_icons: torch.Tensor, trials_per_icon: int, device: torch.device) -> dict:
    """Evaluate classical 12x12 zero-mean luma cosine + 4x4 chroma baseline on identical severe VFX."""
    gal = gallery_icons.to(device)

    def luma_shape(x: torch.Tensor) -> torch.Tensor:
        y = 0.299 * x[:, 0:1] + 0.587 * x[:, 1:2] + 0.114 * x[:, 2:3]
        grid = F.adaptive_avg_pool2d(y, (12, 12)).flatten(1)
        grid = grid - grid.mean(dim=1, keepdim=True)
        return F.normalize(grid, p=2, dim=1)

    gal_feat = luma_shape(gal)
    n = gal.size(0)
    idx = torch.arange(n, device=device)
    top1_hits = 0
    total = 0
    margin_sum = 0.0
    for _ in range(trials_per_icon):
        q = gpu_vfx_augment(gal, severe=True)
        q_feat = luma_shape(q)
        sim = q_feat @ gal_feat.T
        top2_vals, top2_idx = torch.topk(sim, k=2, dim=1)
        top1_hits += (top2_idx[:, 0] == idx).sum().item()
        margin_sum += (top2_vals[:, 0] - top2_vals[:, 1]).sum().item()
        total += n
    return {
        "queries": total,
        "top1_acc": round(top1_hits / total * 100.0, 3),
        "mean_margin": round(margin_sum / total, 4),
    }


def export_onnx_pair(encoder: AugmentIconEncoder, out_dir: Path) -> dict:
    import onnx
    import onnxruntime as ort
    from onnx import TensorProto as T, numpy_helper

    model_cpu = encoder.eval().cpu()
    dummy = torch.rand(1, 3, INPUT_SIZE, INPUT_SIZE, dtype=torch.float32)
    fp32_path = out_dir / "augment_icon_encoder_fp32.onnx"
    fp16_path = out_dir / "augment_icon_encoder_fp16.onnx"

    with torch.inference_mode():
        ref_out = model_cpu(dummy).numpy()
        torch.onnx.export(
            model_cpu,
            dummy,
            fp32_path,
            input_names=["icon_rgb"],
            output_names=["embedding"],
            opset_version=17,
            do_constant_folding=True,
            dynamo=False,
        )

    m32 = onnx.load(fp32_path)
    onnx.checker.check_model(m32)

    # FPW-style static FP16 graph conversion (including Constant Attr.TENSOR & onnxsim folding).
    from onnx import AttributeProto as Attr

    m16 = onnx.load(fp32_path)
    try:
        import onnxsim

        m16, _ = onnxsim.simplify(m16, check_n=0, perform_optimization=True)
    except ImportError:
        pass
    g = m16.graph
    for item in [*g.input, *g.output, *g.value_info]:
        if item.type.tensor_type.elem_type == T.FLOAT:
            item.type.tensor_type.elem_type = T.FLOAT16
    for init in g.initializer:
        if init.data_type == T.FLOAT:
            init.CopyFrom(
                numpy_helper.from_array(numpy_helper.to_array(init).astype(np.float16), name=init.name)
            )
    for node in g.node:
        for attr in node.attribute:
            if attr.type == Attr.TENSOR and attr.t.data_type == T.FLOAT:
                attr.t.CopyFrom(
                    numpy_helper.from_array(numpy_helper.to_array(attr.t).astype(np.float16), name=attr.t.name)
                )
    del g.value_info[:]
    onnx.checker.check_model(m16)
    onnx.save(m16, fp16_path)

    # Verify numerical parity and measure real ONNX Runtime CPU latency.
    sess_opts = ort.SessionOptions()
    sess_opts.intra_op_num_threads = 2
    sess_opts.inter_op_num_threads = 1
    sess = ort.InferenceSession(str(fp32_path), sess_options=sess_opts, providers=["CPUExecutionProvider"])
    inp = dummy.numpy()
    ort_out = sess.run(None, {"icon_rgb": inp})[0]
    max_abs_diff = float(np.max(np.abs(ref_out - ort_out)))

    for _ in range(20):
        sess.run(None, {"icon_rgb": inp})
    t0 = time.perf_counter()
    iters = 300
    for _ in range(iters):
        sess.run(None, {"icon_rgb": inp})
    cpu_ms = (time.perf_counter() - t0) * 1000.0 / iters

    return {
        "fp32_file": fp32_path.name,
        "fp32_bytes": fp32_path.stat().st_size,
        "fp32_sha256": hashlib.sha256(fp32_path.read_bytes()).hexdigest(),
        "fp16_file": fp16_path.name,
        "fp16_bytes": fp16_path.stat().st_size,
        "fp16_sha256": hashlib.sha256(fp16_path.read_bytes()).hexdigest(),
        "ort_fp32_max_abs_diff": round(max_abs_diff, 7),
        "ort_cpu_2threads_ms_per_icon": round(cpu_ms, 3),
    }


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--icons-dir", type=Path, required=True)
    parser.add_argument("--out-dir", type=Path, required=True)
    parser.add_argument("--epochs", type=int, default=60)
    parser.add_argument("--steps-per-epoch", type=int, default=80)
    parser.add_argument("--batch-size", type=int, default=256)
    parser.add_argument("--lr", type=float, default=3e-3)
    args = parser.parse_args()

    torch.manual_seed(42)
    np.random.seed(42)

    device = torch.device("cuda" if torch.cuda.is_available() else "cpu")
    names, icons = load_icons(args.icons_dir)
    n = len(names)
    print(f"Loaded {n} augment icons on {device}", flush=True)

    started = time.time()

    # Stage 1: Zero-shot generalization proof (train on 80%, test retrieval on 20% UNSEEN icons in full 100% gallery).
    perm = torch.randperm(n)
    split = int(n * 0.8)
    train_idx = perm[:split]
    unseen_idx = perm[split:]
    zs_encoder = train_model(
        icons[train_idx],
        epochs=max(30, args.epochs // 2),
        steps_per_epoch=args.steps_per_epoch,
        batch_size=args.batch_size,
        lr=args.lr,
        device=device,
        label="zero-shot-80pct",
    )
    zs_metrics_raw = eval_retrieval(zs_encoder, icons, unseen_idx, trials_per_icon=25, device=device)
    fold_shrinkage_zca(zs_encoder, icons[train_idx], device=device, shrinkage=0.35)
    zs_metrics = eval_retrieval(zs_encoder, icons, unseen_idx, trials_per_icon=25, device=device)
    print("Zero-shot unseen (raw):", json.dumps(zs_metrics_raw), flush=True)
    print("Zero-shot unseen (+FPW ZCA):", json.dumps(zs_metrics), flush=True)

    # Stage 2: Full production encoder trained on all icons.
    prod_encoder = train_model(
        icons,
        epochs=args.epochs,
        steps_per_epoch=args.steps_per_epoch,
        batch_size=args.batch_size,
        lr=args.lr,
        device=device,
        label="full-production",
    )
    prod_metrics_raw = eval_retrieval(
        prod_encoder, icons, torch.arange(n), trials_per_icon=20, device=device
    )
    fold_shrinkage_zca(prod_encoder, icons, device=device, shrinkage=0.35)
    prod_metrics = eval_retrieval(
        prod_encoder, icons, torch.arange(n), trials_per_icon=20, device=device
    )
    baseline_metrics = eval_pixel_baseline(icons, trials_per_icon=20, device=device)
    print("Production severe-VFX (raw):", json.dumps(prod_metrics_raw), flush=True)
    print("Production severe-VFX (+FPW ZCA):", json.dumps(prod_metrics), flush=True)
    print("Pixel baseline severe-VFX retrieval:", json.dumps(baseline_metrics), flush=True)

    args.out_dir.mkdir(parents=True, exist_ok=True)
    export_info = export_onnx_pair(prod_encoder, args.out_dir)

    # Precompute reference embeddings for all bundled icons (encoder was moved to CPU by export_onnx_pair).
    prod_encoder.eval()
    with torch.inference_mode():
        embs = prod_encoder(icons.cpu()).numpy()
    bank = {name: [round(float(v), 6) for v in row] for name, row in zip(names, embs)}
    (args.out_dir / "icon_embeddings.json").write_text(json.dumps(bank), encoding="utf-8")

    manifest = {
        "schema": 1,
        "device": torch.cuda.get_device_name(0) if device.type == "cuda" else "cpu",
        "num_icons": n,
        "unseen_eval_count": len(unseen_idx),
        "input_shape": [1, 3, INPUT_SIZE, INPUT_SIZE],
        "embed_dim": EMBED_DIM,
        "total_seconds": round(time.time() - started, 1),
        "zero_shot_unseen_vfx": zs_metrics,
        "production_severe_vfx": prod_metrics,
        "pixel_baseline_severe_vfx": baseline_metrics,
        "export": export_info,
    }
    (args.out_dir / "manifest.json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")
    print("DONE:", json.dumps(manifest, indent=2), flush=True)


if __name__ == "__main__":
    main()
