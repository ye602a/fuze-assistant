//! Top-right click-through Direct2D Hextech banner for objective enemy god-roll alerts.
//!
//! Zero idle cost: hidden with no redraws when no alerts are active; auto-fades out after 4.5s.
use super::*;
use fuze_data::enemy_threats::{EnemyThreatAlert, ThreatConfidence, ThreatKind};
use std::collections::HashSet;

const BANNER_CARD_W: f32 = 348.0;
const BANNER_CARD_H: f32 = 66.0;
const BANNER_GAP: f32 = 6.0;
const BANNER_PAD: f32 = 8.0;
const BANNER_MAX_VISIBLE: usize = 3;
const BANNER_CANVAS_W: u32 = 364;
const BANNER_CANVAS_H: u32 = 226; // 3 * 66 + 2 * 6 + 16 padding
const BANNER_IN_MS: f32 = 240.0;
const BANNER_LIFE_MS: f32 = 4500.0;
const BANNER_OUT_MS: f32 = 420.0;
const ALERT_CRIMSON: u32 = 0xe86158;
const ALERT_PRISMATIC: u32 = 0xd694f6;
const ALERT_SUSPECTED: u32 = 0xd8b36a;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

#[derive(Clone)]
struct ActiveToast {
    alert: EnemyThreatAlert,
    shown_at: Instant,
}

struct BannerFormats {
    badge: IDWriteTextFormat,
    headline: IDWriteTextFormat,
    rate_num: IDWriteTextFormat,
    delta_num: IDWriteTextFormat,
    meta: IDWriteTextFormat,
    emblem: IDWriteTextFormat,
}

impl BannerFormats {
    unsafe fn new(
        write: &IDWriteFactory,
        num_font: &str,
        collection: Option<&IDWriteFontCollection>,
    ) -> Result<Self> {
        let make = |family: &str,
                    coll: Option<&IDWriteFontCollection>,
                    weight: DWRITE_FONT_WEIGHT,
                    size: f32,
                    align: DWRITE_TEXT_ALIGNMENT|
         -> Result<IDWriteTextFormat> {
            let fam = wide(family);
            let fmt = write.CreateTextFormat(
                windows::core::PCWSTR(fam.as_ptr()),
                coll,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!("zh-CN"),
            )?;
            fmt.SetTextAlignment(align)?;
            fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            Ok(fmt)
        };
        Ok(Self {
            badge: make(
                "Microsoft YaHei UI",
                None,
                DWRITE_FONT_WEIGHT_BOLD,
                10.5,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            )?,
            headline: make(
                "Microsoft YaHei UI",
                None,
                DWRITE_FONT_WEIGHT_BOLD,
                14.0,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            )?,
            rate_num: make(
                num_font,
                collection,
                DWRITE_FONT_WEIGHT_BOLD,
                16.5,
                DWRITE_TEXT_ALIGNMENT_TRAILING,
            )?,
            delta_num: make(
                num_font,
                collection,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                11.0,
                DWRITE_TEXT_ALIGNMENT_TRAILING,
            )?,
            meta: make(
                "Microsoft YaHei UI",
                None,
                DWRITE_FONT_WEIGHT_NORMAL,
                10.5,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            )?,
            emblem: make(
                num_font,
                collection,
                DWRITE_FONT_WEIGHT_EXTRA_BOLD,
                15.0,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            )?,
        })
    }
}

struct ToastPalette {
    tag: &'static str,
    emblem: &'static str,
    accent: u32,
    border_top: u32,
    border_bot: u32,
    tint_bg: u32,
}

fn toast_palette(alert: &EnemyThreatAlert) -> ToastPalette {
    if alert.confidence == ThreatConfidence::SuspectedGroup {
        return ToastPalette {
            tag: "疑似敌方天胡",
            emblem: "?",
            accent: ALERT_SUSPECTED,
            border_top: 0xe6c884,
            border_bot: 0x6b5324,
            tint_bg: 0x1e190e,
        };
    }
    if alert.kind == ThreatKind::Combo {
        return ToastPalette {
            tag: "敌方组合天胡",
            emblem: "★",
            accent: ALERT_CRIMSON,
            border_top: 0xf48b7e,
            border_bot: 0x7c2d2a,
            tint_bg: 0x241114,
        };
    }
    match alert.rarity {
        2 => ToastPalette {
            tag: "敌方棱彩天胡",
            emblem: "!",
            accent: ALERT_PRISMATIC,
            border_top: 0xe3b4ff,
            border_bot: 0x6a3c8c,
            tint_bg: 0x1b1224,
        },
        1 => ToastPalette {
            tag: "敌方黄金天胡",
            emblem: "!",
            accent: GOLD_BRIGHT,
            border_top: GOLD_BRIGHT,
            border_bot: GOLD_ANTIQUE,
            tint_bg: 0x1d180d,
        },
        _ => ToastPalette {
            tag: "敌方白银天胡",
            emblem: "!",
            accent: CYAN,
            border_top: 0x6bf0e5,
            border_bot: 0x1b6d68,
            tint_bg: 0x0a1f22,
        },
    }
}

fn format_samples(samples: u64) -> String {
    if samples >= 10_000 {
        format!("{:.1}万场统计", samples as f64 / 10_000.0)
    } else {
        format!("{samples} 场统计")
    }
}

fn toast_anim(elapsed_ms: f32) -> (f32, f32, f32, f32) {
    // Returns (alpha, slide_x_px, slide_y_px, remaining_fraction)
    let remaining = (1.0 - elapsed_ms / BANNER_LIFE_MS).clamp(0.0, 1.0);
    if elapsed_ms < BANNER_IN_MS {
        let t = (elapsed_ms / BANNER_IN_MS).clamp(0.0, 1.0);
        let ease = 1.0 - (1.0 - t).powi(3);
        (ease, (1.0 - ease) * 26.0, 0.0, remaining)
    } else if elapsed_ms > BANNER_LIFE_MS - BANNER_OUT_MS {
        let t = ((elapsed_ms - (BANNER_LIFE_MS - BANNER_OUT_MS)) / BANNER_OUT_MS).clamp(0.0, 1.0);
        let ease = 1.0 - t * t;
        (ease, 0.0, -t * 6.0, remaining)
    } else {
        (1.0, 0.0, 0.0, remaining)
    }
}

unsafe fn draw_toast_card(
    factory: &ID2D1Factory,
    target: &ID2D1RenderTarget,
    brush: &ID2D1SolidColorBrush,
    fmts: &BannerFormats,
    alert: &EnemyThreatAlert,
    x: f32,
    y: f32,
    alpha: f32,
    remaining: f32,
) {
    if alpha <= 0.01 {
        return;
    }
    let pal = toast_palette(alert);
    let w = BANNER_CARD_W;
    let h = BANNER_CARD_H;

    // 1. Chamfered petrol-obsidian card with subtle rarity-tinted top sheen.
    if let Ok(card_path) = chamfered_path(factory, rect(x, y, w, h), 7.0) {
        if let Ok(bg) = linear_gradient_v(
            target,
            y,
            y + h,
            &[(0.0, 0x10222b, 0.94 * alpha), (1.0, 0x061015, 0.96 * alpha)],
        ) {
            target.FillGeometry(&card_path, &bg, None);
        } else {
            brush.SetColor(&color_a(BG, 0.95 * alpha));
            target.FillGeometry(&card_path, brush, None);
        }
        // Subtle left accent glow panel neatly inset from chamfered corners.
        brush.SetColor(&color_a(pal.tint_bg, 0.72 * alpha));
        target.FillRectangle(&rect(x + 6.0, y + 2.0, 46.0, h - 4.0), brush);

        // Crisp chamfered Hextech border.
        if let Ok(border) = linear_gradient_v(
            target,
            y,
            y + h,
            &[
                (0.0, pal.border_top, 0.86 * alpha),
                (1.0, pal.border_bot, 0.62 * alpha),
            ],
        ) {
            target.DrawGeometry(&card_path, &border, 1.35, None);
        }
    }

    // 2. Left 3.5px vertical accent bar.
    brush.SetColor(&color_a(pal.accent, 0.95 * alpha));
    target.FillRectangle(&rect(x + 1.0, y + 8.0, 3.5, h - 16.0), brush);

    // 3. Faceted Hextech diamond emblem (centered at x + 28, y + 32).
    let dcx = x + 28.0;
    let dcy = y + 32.0;
    if let Ok(gem) = diamond_path(factory, dcx, dcy, 14.5) {
        brush.SetColor(&color_a(pal.tint_bg, 0.96 * alpha));
        target.FillGeometry(&gem, brush, None);
        brush.SetColor(&color_a(pal.accent, 0.92 * alpha));
        target.DrawGeometry(&gem, brush, 1.4, None);
    }
    let emblem_w = wide(pal.emblem);
    brush.SetColor(&color_a(pal.accent, alpha));
    target.DrawText(
        &emblem_w[..emblem_w.len() - 1],
        &fmts.emblem,
        &rect(dcx - 12.0, dcy - 12.0, 24.0, 24.0),
        brush,
        D2D1_DRAW_TEXT_OPTIONS_CLIP,
        DWRITE_MEASURING_MODE_NATURAL,
    );

    // 4. Text column: x + 54 .. x + w - 14.
    let tx = x + 54.0;
    let content_r = x + w - 14.0;

    // Row 1 Left: Category tag with tiny diamond dot.
    if let Ok(dot) = diamond_path(factory, tx + 3.5, y + 15.0, 3.0) {
        brush.SetColor(&color_a(pal.accent, 0.95 * alpha));
        target.FillGeometry(&dot, brush, None);
    }
    let tag_w = wide(pal.tag);
    brush.SetColor(&color_a(pal.accent, 0.96 * alpha));
    target.DrawText(
        &tag_w[..tag_w.len() - 1],
        &fmts.badge,
        &rect(tx + 10.0, y + 7.0, 128.0, 16.0),
        brush,
        D2D1_DRAW_TEXT_OPTIONS_CLIP,
        DWRITE_MEASURING_MODE_NATURAL,
    );

    // Row 1 Right: Winrate % + Delta % (Google Sans Flex tabular numerals).
    let rate_text = format!("{:.1}%", alert.win_rate * 100.0);
    let delta_text = format!("{:+.1}%", alert.delta_points);
    let delta_w = wide(&delta_text);
    let rate_w = wide(&rate_text);
    brush.SetColor(&color_a(pal.accent, 0.96 * alpha));
    target.DrawText(
        &delta_w[..delta_w.len() - 1],
        &fmts.delta_num,
        &rect(content_r - 52.0, y + 8.0, 52.0, 16.0),
        brush,
        D2D1_DRAW_TEXT_OPTIONS_CLIP,
        DWRITE_MEASURING_MODE_NATURAL,
    );
    brush.SetColor(&color_a(TEXT, alpha));
    target.DrawText(
        &rate_w[..rate_w.len() - 1],
        &fmts.rate_num,
        &rect(content_r - 116.0, y + 5.0, 62.0, 20.0),
        brush,
        D2D1_DRAW_TEXT_OPTIONS_CLIP,
        DWRITE_MEASURING_MODE_NATURAL,
    );

    // Row 2: Main headline (Hero · Augment / Combo; avoid repeating "疑似" already shown in badge).
    let clean_label = if alert.confidence == ThreatConfidence::SuspectedGroup {
        alert
            .augment_label
            .strip_prefix("疑似")
            .unwrap_or(&alert.augment_label)
    } else {
        &alert.augment_label
    };
    let headline_str = format!("{} · {}", alert.champion_name, clean_label);
    let head_w = wide(&headline_str);
    brush.SetColor(&color_a(TEXT, alpha));
    target.DrawText(
        &head_w[..head_w.len() - 1],
        &fmts.headline,
        &rect(tx, y + 24.0, content_r - tx, 20.0),
        brush,
        D2D1_DRAW_TEXT_OPTIONS_CLIP,
        DWRITE_MEASURING_MODE_NATURAL,
    );

    // Row 3: Sample count & honest provenance note.
    let meta_str = format!("{} · 客观胜率参考", format_samples(alert.samples));
    let meta_w = wide(&meta_str);
    brush.SetColor(&color_a(MUTED, 0.90 * alpha));
    target.DrawText(
        &meta_w[..meta_w.len() - 1],
        &fmts.meta,
        &rect(tx, y + 45.0, content_r - tx, 15.0),
        brush,
        D2D1_DRAW_TEXT_OPTIONS_CLIP,
        DWRITE_MEASURING_MODE_NATURAL,
    );

    // 5. Bottom-edge 2px decay bar (smoothly shrinks over 4.5s).
    let bar_x = x + 8.0;
    let bar_w = (w - 16.0) * remaining;
    brush.SetColor(&color_a(LINE, 0.45 * alpha));
    target.FillRectangle(&rect(bar_x, y + h - 3.5, w - 16.0, 2.0), brush);
    if bar_w > 1.0 {
        brush.SetColor(&color_a(pal.accent, 0.85 * alpha));
        target.FillRectangle(&rect(bar_x, y + h - 3.5, bar_w, 2.0), brush);
    }
}

unsafe fn paint_toasts(
    factory: &ID2D1Factory,
    target: &ID2D1RenderTarget,
    brush: &ID2D1SolidColorBrush,
    fmts: &BannerFormats,
    toasts: &[(EnemyThreatAlert, f32)],
) -> Result<()> {
    target.BeginDraw();
    let scale = target.GetSize().width / BANNER_CANVAS_W as f32;
    target.SetTransform(&windows_numerics::Matrix3x2 {
        M11: scale,
        M12: 0.0,
        M21: 0.0,
        M22: scale,
        M31: 0.0,
        M32: 0.0,
    });
    target.Clear(Some(&D2D1_COLOR_F {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.0,
    }));
    for (idx, (alert, elapsed_ms)) in toasts.iter().take(BANNER_MAX_VISIBLE).enumerate() {
        let (alpha, dx, dy, rem) = toast_anim(*elapsed_ms);
        let x = BANNER_PAD + dx;
        let y = BANNER_PAD + idx as f32 * (BANNER_CARD_H + BANNER_GAP) + dy;
        draw_toast_card(factory, target, brush, fmts, alert, x, y, alpha, rem);
    }
    target.EndDraw(None, None)
}

unsafe extern "system" fn banner_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

struct BannerLayered {
    dib: DibGuard,
    width: u32,
    height: u32,
    dc_target: ID2D1DCRenderTarget,
    brush: ID2D1SolidColorBrush,
}

impl BannerLayered {
    unsafe fn new(factory: &ID2D1Factory, width: u32, height: u32) -> Result<Self> {
        let width = width.max(1);
        let height = height.max(1);
        let mem_dc = CreateCompatibleDC(None);
        if mem_dc.is_invalid() {
            return Err(windows::core::Error::from_win32());
        }
        let mut dib = DibGuard {
            mem_dc,
            bitmap: HBITMAP::default(),
            old_bitmap: HGDIOBJ::default(),
        };
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        dib.bitmap = CreateDIBSection(Some(dib.mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)?;
        let old = SelectObject(dib.mem_dc, dib.bitmap.into());
        if old.is_invalid() || old.0 as isize == -1 {
            return Err(windows::core::Error::from_win32());
        }
        dib.old_bitmap = old;
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        let dc_target = factory.CreateDCRenderTarget(&props)?;
        let target: ID2D1RenderTarget = dc_target.cast()?;
        let brush = target.CreateSolidColorBrush(&color(TEXT), None)?;
        Ok(Self {
            dib,
            width,
            height,
            dc_target,
            brush,
        })
    }
}

/// Top-right click-through Direct2D overlay for enemy augment god-roll warnings.
pub struct ThreatBannerOverlay {
    _com: Com,
    _font: Option<EmbeddedFont>,
    factory: ID2D1Factory,
    formats: BannerFormats,
    hwnd: HWND,
    layered: Option<BannerLayered>,
    visible: bool,
    seen_keys: HashSet<String>,
    active: Vec<ActiveToast>,
}

impl ThreatBannerOverlay {
    pub fn new(offline: bool) -> Result<Self> {
        let _com = Com::new()?;
        let factory: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
        let write: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };
        let font = unsafe { load_google_sans_flex(&write) };
        let (num_font, collection) = font
            .as_ref()
            .map(|f| ("Google Sans Flex", Some(&f.collection)))
            .unwrap_or(("Segoe UI", None));
        let formats = unsafe { BannerFormats::new(&write, num_font, collection)? };

        let hwnd = unsafe {
            let instance = GetModuleHandleW(None)?;
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(banner_wnd_proc),
                hInstance: instance.into(),
                lpszClassName: w!("FuzeThreatBanner"),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                ..Default::default()
            });
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW
                    | WS_EX_TOPMOST,
                w!("FuzeThreatBanner"),
                w!("符择 · 敌方天胡提示"),
                WS_POPUP,
                0,
                0,
                BANNER_CANVAS_W as i32,
                BANNER_CANVAS_H as i32,
                None,
                None,
                Some(instance.into()),
                None,
            )?;
            if !offline {
                let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
            }
            hwnd
        };

        Ok(Self {
            _com,
            _font: font,
            factory,
            formats,
            hwnd,
            layered: None,
            visible: false,
            seen_keys: HashSet::new(),
            active: Vec::new(),
        })
    }

    pub fn clear(&mut self) {
        self.seen_keys.clear();
        self.active.clear();
        self.hide();
    }

    pub fn sync(&mut self, alerts: &[EnemyThreatAlert], allow_show: bool) {
        if alerts.is_empty() {
            if !self.seen_keys.is_empty() || !self.active.is_empty() {
                self.clear();
            }
            return;
        }
        let now = Instant::now();
        for alert in alerts {
            if self.seen_keys.insert(alert.key.clone()) && allow_show {
                self.active.push(ActiveToast {
                    alert: alert.clone(),
                    shown_at: now,
                });
                if self.active.len() > BANNER_MAX_VISIBLE {
                    self.active.remove(0);
                }
            }
        }
        if !allow_show {
            self.active.clear();
            self.hide();
        } else {
            self.tick();
        }
    }

    pub fn tick(&mut self) {
        if self.active.is_empty() {
            if self.visible {
                self.hide();
            }
            return;
        }
        let now = Instant::now();
        self.active
            .retain(|t| now.duration_since(t.shown_at).as_secs_f32() * 1000.0 < BANNER_LIFE_MS);
        if self.active.is_empty() {
            self.hide();
            return;
        }
        unsafe {
            let (rect_area, fg_ok) = match active_game_viewport() {
                Some((r, ok)) => (r, ok),
                None => {
                    self.hide();
                    return;
                }
            };
            if !fg_ok {
                self.hide();
                return;
            }
            let gw = (rect_area.right - rect_area.left).max(1) as f64;
            let gh = (rect_area.bottom - rect_area.top).max(1) as f64;
            let (origin_x, ui_w, ui_h) = fuze_contract::titles::ui_viewport(gw as u32, gh as u32);
            let origin_y = (gh - ui_h) * 0.5;
            let scale = (ui_h / 1080.0).clamp(0.72, 2.0) as f32;
            let pw = (BANNER_CANVAS_W as f32 * scale).round().max(1.0) as u32;
            let ph = (BANNER_CANVAS_H as f32 * scale).round().max(1.0) as u32;
            let px = (rect_area.left as f64 + origin_x + ui_w - pw as f64 - 16.0 * scale as f64)
                .round() as i32;
            let py = (rect_area.top as f64 + origin_y + ui_h * 0.068).round() as i32;

            let need_new = self
                .layered
                .as_ref()
                .is_none_or(|b| b.width != pw || b.height != ph);
            if need_new {
                self.layered = BannerLayered::new(&self.factory, pw, ph).ok();
            }
            let Some(buf) = self.layered.as_mut() else {
                return;
            };
            let rc = RECT {
                left: 0,
                top: 0,
                right: pw as i32,
                bottom: ph as i32,
            };
            if buf.dc_target.BindDC(buf.dib.mem_dc, &rc).is_err() {
                return;
            }
            let Ok(target): Result<ID2D1RenderTarget> = buf.dc_target.cast() else {
                return;
            };
            let items: Vec<_> = self
                .active
                .iter()
                .map(|t| {
                    (
                        t.alert.clone(),
                        now.duration_since(t.shown_at).as_secs_f32() * 1000.0,
                    )
                })
                .collect();
            if paint_toasts(&self.factory, &target, &buf.brush, &self.formats, &items).is_err() {
                return;
            }
            let dst_pt = POINT { x: px, y: py };
            let src_pt = POINT { x: 0, y: 0 };
            let size = SIZE {
                cx: pw as i32,
                cy: ph as i32,
            };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&dst_pt),
                Some(&size),
                Some(buf.dib.mem_dc),
                Some(&src_pt),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            if !self.visible {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                self.visible = true;
            }
        }
    }

    fn hide(&mut self) {
        if self.visible {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            self.visible = false;
        }
    }

    /// Render an offline high-DPI preview PNG of the stacked Hextech threat banner styles for visual review.
    #[cfg(test)]
    pub(crate) fn render_review_png(
        path: &Path,
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let _com = Com::new()?;
        let factory: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
        let write: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };
        let wic: IWICImagingFactory =
            unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)? };
        let font = unsafe { load_google_sans_flex(&write) };
        let (num_font, collection) = font
            .as_ref()
            .map(|f| ("Google Sans Flex", Some(&f.collection)))
            .unwrap_or(("Segoe UI", None));
        let formats = unsafe { BannerFormats::new(&write, num_font, collection)? };

        let scale = 2u32;
        let w = BANNER_CANVAS_W * scale;
        let h = BANNER_CANVAS_H * scale;
        let bitmap = unsafe {
            wic.CreateBitmap(w, h, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad)?
        };
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        let target = unsafe { factory.CreateWicBitmapRenderTarget(&bitmap, &props)? };
        let brush = unsafe { target.CreateSolidColorBrush(&color(TEXT), None)? };

        let samples = vec![
            (
                EnemyThreatAlert {
                    key: "51:combo:1004+1325".into(),
                    champion_id: 51,
                    champion_name: "凯特琳".into(),
                    kind: ThreatKind::Single,
                    confidence: ThreatConfidence::Confirmed,
                    rarity: 2,
                    augment_ids: vec![1325],
                    augment_label: "亮出你的剑".into(),
                    win_rate: 0.636,
                    delta_points: 14.0,
                    samples: 48_706,
                    headline: "凯特琳 · 亮出你的剑".into(),
                    detail: "胜率 63.6% (+14.0%) · 48706 场".into(),
                },
                900.0,
            ),
            (
                EnemyThreatAlert {
                    key: "157:combo:1029+3048".into(),
                    champion_id: 157,
                    champion_name: "亚索".into(),
                    kind: ThreatKind::Combo,
                    confidence: ThreatConfidence::Confirmed,
                    rarity: 2,
                    augment_ids: vec![1029, 3048],
                    augment_label: "秘术冲拳 + 弹跳蜜蜂".into(),
                    win_rate: 0.786,
                    delta_points: 19.2,
                    samples: 2_003,
                    headline: "亚索 · 秘术冲拳 + 弹跳蜜蜂".into(),
                    detail: "组合胜率 78.6% (+19.2%) · 2003 场".into(),
                },
                2100.0,
            ),
            (
                EnemyThreatAlert {
                    key: "223:suspected:1074+3058".into(),
                    champion_id: 223,
                    champion_name: "塔姆".into(),
                    kind: ThreatKind::Single,
                    confidence: ThreatConfidence::SuspectedGroup,
                    rarity: 1,
                    augment_ids: vec![1074, 3058],
                    augment_label: "疑似「小蜜蜂！！！ / 钢化你心」".into(),
                    win_rate: 0.617,
                    delta_points: 6.3,
                    samples: 14_200,
                    headline: "塔姆 · 疑似「小蜜蜂！！！ / 钢化你心」".into(),
                    detail: "胜率 61.7% (+6.3%) · 14200 场".into(),
                },
                3300.0,
            ),
        ];

        unsafe {
            paint_toasts(&factory, &target, &brush, &formats, &samples)?;
        }
        let mut raw = vec![0u8; (w * h * 4) as usize];
        unsafe {
            bitmap.CopyPixels(std::ptr::null(), w * 4, &mut raw)?;
        }
        // Composite premultiplied BGRA onto a realistic dark in-game Howling Abyss background so visual review matches live play.
        let mut rgba = image::RgbaImage::new(w, h);
        for (px, chunk) in rgba.pixels_mut().zip(raw.chunks_exact(4)) {
            let a = chunk[3] as f32 / 255.0;
            let inv = 1.0 - a;
            let bg = [14.0f32, 26.0, 38.0];
            let r = (chunk[2] as f32 + bg[0] * inv).round().clamp(0.0, 255.0) as u8;
            let g = (chunk[1] as f32 + bg[1] * inv).round().clamp(0.0, 255.0) as u8;
            let b = (chunk[0] as f32 + bg[2] * inv).round().clamp(0.0, 255.0) as u8;
            *px = image::Rgba([r, g, b, 255]);
        }
        rgba.save(path)?;
        Ok(())
    }
}

impl Drop for ThreatBannerOverlay {
    fn drop(&mut self) {
        unsafe {
            if IsWindow(Some(self.hwnd)).as_bool() {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toast_anim_eases_in_holds_and_fades_out() {
        let (a0, dx0, _, rem0) = toast_anim(0.0);
        assert!(a0 < 0.01 && dx0 > 20.0 && (rem0 - 1.0).abs() < 1e-4);
        let (a_mid, dx_mid, dy_mid, rem_mid) = toast_anim(2250.0);
        assert!((a_mid - 1.0).abs() < 1e-4 && dx_mid == 0.0 && dy_mid == 0.0);
        assert!((rem_mid - 0.5).abs() < 1e-4);
        let (a_end, _, dy_end, rem_end) = toast_anim(BANNER_LIFE_MS);
        assert!(a_end < 0.01 && dy_end < -5.0 && rem_end == 0.0);
    }

    #[test]
    fn renders_threat_banner_review_png() {
        let out = std::env::var_os("FUZE_THREAT_BANNER_PNG")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("fuze-threat-banner-review.png"));
        ThreatBannerOverlay::render_review_png(&out).unwrap();
        let meta = std::fs::metadata(&out).unwrap();
        assert!(meta.len() > 4096);
    }
}
