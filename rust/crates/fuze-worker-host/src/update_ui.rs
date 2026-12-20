//! Direct2D + DirectWrite Hextech-Obsidian native updater renderer.
//! Shares the exact palette, hierarchy, and visual craft of the main FUZE Slint UI
//! (`#0f252d -> #08161c -> #061015`, `#0b1a21`, brushed gold `#c89b3c`, Hextech teal `#28d4c5`)
//! while keeping `fuze-update.exe` ultra-lightweight (~1.5 MB) with <30 ms cold startup.
use windows::{
    core::{w, Result},
    Win32::{
        Foundation::*,
        Graphics::{
            Direct2D::{Common::*, *},
            DirectWrite::*,
            Dxgi::Common::*,
        },
        System::Com::*,
    },
};

pub(crate) const WIN_W: f32 = 540.0;
pub(crate) const WIN_H: f32 = 368.0;
pub(crate) const HEADER_H: f32 = 46.0;

// Exact main-app Hextech Command Cockpit tokens (components.slint / workbench.slint)
const BG_TOP: u32 = 0x0f252d;
const BG_MID: u32 = 0x08161c;
const BG_BOT: u32 = 0x061015;
const SURFACE: u32 = 0x0b1a21;
const ELEVATED: u32 = 0x11252e;
const PILL_BG: u32 = 0x08151b;
const STROKE: u32 = 0x203740;
const GOLD_DEEP: u32 = 0x463714;
const GOLD_DIM: u32 = 0x785a28;
const GOLD: u32 = 0xc89b3c;
const GOLD_BRIGHT: u32 = 0xf5e8c8;
const MUTED: u32 = 0x8aa0aa;
const IVORY: u32 = 0xebf2f5;
const TEAL: u32 = 0x28d4c5;
const TEAL_DARK: u32 = 0x0d6d68;
const TEAL_BTN: u32 = 0x128e88;
const GREEN: u32 = 0x2ec79a;
const GREEN_BG: u32 = 0x0c2623;
const AMBER_BG: u32 = 0x211c11;
const RED: u32 = 0xd4746a;
const RED_HOVER: u32 = 0x3d1c20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ButtonId {
    Minimize,
    Close,
    Cancel,
    Retry,
    CloseFuze,
    OpenFolder,
    OpenReleases,
    CopyDiag,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct RectF {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}
impl RectF {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }
    fn d2d(&self) -> D2D_RECT_F {
        D2D_RECT_F {
            left: self.x,
            top: self.y,
            right: self.x + self.w,
            bottom: self.y + self.h,
        }
    }
    fn rounded(&self, r: f32) -> D2D1_ROUNDED_RECT {
        D2D1_ROUNDED_RECT {
            rect: self.d2d(),
            radiusX: r,
            radiusY: r,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct UiModel {
    pub stage: u8,
    pub mode: u8,
    pub fraction: f32,
    pub indeterminate: bool,
    pub shimmer_phase: f32,
    pub version_badge: String,
    pub headline: String,
    pub subtitle: String,
    pub speed_text: String,
    pub reuse_text: String,
    pub route_text: String,
    pub footer_hint: String,
    pub can_cancel: bool,
    pub can_close: bool,
    pub error: Option<ErrorModel>,
    pub copied_flash: bool,
    pub hover: Option<ButtonId>,
    pub pressed: Option<ButtonId>,
}

#[derive(Clone, Debug)]
pub(crate) struct ErrorModel {
    pub title: String,
    pub body: String,
    pub staged_ready: bool,
    pub committed_ok: bool,
    pub diag_summary: String,
    pub retry_label: String,
    pub close_notice: Option<(String, bool)>,
    pub close_busy: bool,
}

pub(crate) fn fallback_buttons(model: &UiModel) -> Vec<(RectF, String, bool)> {
    let mut out = vec![(btn_minimize(), "−".into(), false)];
    if model.can_close {
        out.push((btn_close(), "×".into(), false));
    }
    if let Some(err) = &model.error {
        out.push((
            btn_copy_diag(),
            if model.copied_flash {
                "已复制"
            } else {
                "复制诊断"
            }
            .into(),
            false,
        ));
        if err.committed_ok {
            out.push((btn_retry(), "关闭窗口".into(), true));
        } else {
            out.push((
                btn_close_fuze(),
                if err.close_busy {
                    "关闭中…"
                } else {
                    "结束 FUZE"
                }
                .into(),
                false,
            ));
            out.push((btn_open_folder(), "缓存目录".into(), false));
            out.push((btn_open_releases(), "下载包".into(), false));
            out.push((btn_err_close(), "关闭".into(), false));
            out.push((btn_retry(), err.retry_label.clone(), true));
        }
    } else if model.can_cancel {
        out.push((btn_cancel(), "取消更新".into(), false));
    }
    out
}

pub(crate) fn hit_test(model: &UiModel, dip_x: f32, dip_y: f32) -> Option<ButtonId> {
    if btn_minimize().contains(dip_x, dip_y) {
        return Some(ButtonId::Minimize);
    }
    if model.can_close && btn_close().contains(dip_x, dip_y) {
        return Some(ButtonId::Close);
    }
    if let Some(err) = &model.error {
        if btn_copy_diag().contains(dip_x, dip_y) {
            return Some(ButtonId::CopyDiag);
        }
        if err.committed_ok {
            if btn_retry().contains(dip_x, dip_y) {
                return Some(ButtonId::Close);
            }
            return None;
        }
        if !err.close_busy && btn_close_fuze().contains(dip_x, dip_y) {
            return Some(ButtonId::CloseFuze);
        }
        if btn_open_folder().contains(dip_x, dip_y) {
            return Some(ButtonId::OpenFolder);
        }
        if btn_open_releases().contains(dip_x, dip_y) {
            return Some(ButtonId::OpenReleases);
        }
        if btn_err_close().contains(dip_x, dip_y) {
            return Some(ButtonId::Close);
        }
        if btn_retry().contains(dip_x, dip_y) {
            return Some(ButtonId::Retry);
        }
    } else if model.can_cancel && btn_cancel().contains(dip_x, dip_y) {
        return Some(ButtonId::Cancel);
    }
    None
}

const fn btn_minimize() -> RectF {
    RectF::new(WIN_W - 72.0, 10.0, 28.0, 24.0)
}
const fn btn_close() -> RectF {
    RectF::new(WIN_W - 40.0, 10.0, 28.0, 24.0)
}
const fn btn_cancel() -> RectF {
    RectF::new(WIN_W - 130.0, 314.0, 110.0, 34.0)
}
const fn btn_close_fuze() -> RectF {
    RectF::new(20.0, 314.0, 88.0, 34.0)
}
const fn btn_open_folder() -> RectF {
    RectF::new(116.0, 314.0, 80.0, 34.0)
}
const fn btn_open_releases() -> RectF {
    RectF::new(204.0, 314.0, 72.0, 34.0)
}
const fn btn_err_close() -> RectF {
    RectF::new(284.0, 314.0, 60.0, 34.0)
}
const fn btn_retry() -> RectF {
    RectF::new(354.0, 314.0, 166.0, 34.0)
}
const fn btn_copy_diag() -> RectF {
    RectF::new(426.0, 252.0, 68.0, 24.0)
}

fn color(rgb: u32, alpha: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((rgb >> 16) & 0xff) as f32 / 255.0,
        g: ((rgb >> 8) & 0xff) as f32 / 255.0,
        b: (rgb & 0xff) as f32 / 255.0,
        a: alpha,
    }
}

struct ComGuard(bool);
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct Fonts {
    brand: IDWriteTextFormat,
    brand_sub: IDWriteTextFormat,
    badge: IDWriteTextFormat,
    step: IDWriteTextFormat,
    headline: IDWriteTextFormat,
    pct: IDWriteTextFormat,
    body: IDWriteTextFormat,
    pill_label: IDWriteTextFormat,
    pill_value: IDWriteTextFormat,
    small: IDWriteTextFormat,
    button: IDWriteTextFormat,
    button_bold: IDWriteTextFormat,
}

impl Fonts {
    fn new(dw: &IDWriteFactory) -> Result<Self> {
        let mk = |size: f32,
                  weight: DWRITE_FONT_WEIGHT,
                  align: DWRITE_TEXT_ALIGNMENT,
                  para: DWRITE_PARAGRAPH_ALIGNMENT,
                  wrap: bool|
         -> Result<IDWriteTextFormat> {
            unsafe {
                let fmt = dw.CreateTextFormat(
                    w!("Microsoft YaHei UI"),
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("zh-CN"),
                )?;
                let _ = fmt.SetTextAlignment(align);
                let _ = fmt.SetParagraphAlignment(para);
                let _ = fmt.SetWordWrapping(if wrap {
                    DWRITE_WORD_WRAPPING_WRAP
                } else {
                    DWRITE_WORD_WRAPPING_NO_WRAP
                });
                Ok(fmt)
            }
        };
        Ok(Self {
            brand: mk(
                14.0,
                DWRITE_FONT_WEIGHT_BOLD,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
            )?,
            brand_sub: mk(
                11.5,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
            )?,
            badge: mk(
                11.0,
                DWRITE_FONT_WEIGHT_BOLD,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
            )?,
            step: mk(
                11.0,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
            )?,
            headline: mk(
                16.0,
                DWRITE_FONT_WEIGHT_BOLD,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
            )?,
            pct: mk(
                16.0,
                DWRITE_FONT_WEIGHT_BOLD,
                DWRITE_TEXT_ALIGNMENT_TRAILING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
            )?,
            body: mk(
                12.0,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
                true,
            )?,
            pill_label: mk(
                10.5,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
            )?,
            pill_value: mk(
                13.0,
                DWRITE_FONT_WEIGHT_BOLD,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
            )?,
            small: mk(
                11.0,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
            )?,
            button: mk(
                12.0,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
            )?,
            button_bold: mk(
                12.5,
                DWRITE_FONT_WEIGHT_BOLD,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
            )?,
        })
    }
}

pub(crate) struct Renderer {
    // Rust drops struct fields in declaration order: declare ComGuard LAST so all COM objects
    // (`target`, `fonts`, `_dw`, `d2d`) are released cleanly BEFORE `CoUninitialize()` runs.
    d2d: ID2D1Factory,
    _dw: IDWriteFactory,
    fonts: Fonts,
    target: Option<ID2D1HwndRenderTarget>,
    dpi: f32,
    _com: ComGuard,
}

impl Renderer {
    pub(crate) fn new() -> Result<Self> {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let com = ComGuard(hr == S_OK || hr == S_FALSE);
        let d2d: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
        let dw: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };
        let fonts = Fonts::new(&dw)?;
        Ok(Self {
            d2d,
            _dw: dw,
            fonts,
            target: None,
            dpi: 96.0,
            _com: com,
        })
    }

    pub(crate) fn set_dpi(&mut self, dpi: f32, phys_w: u32, phys_h: u32) {
        self.dpi = dpi.max(96.0);
        let resize_failed = if let Some(rt) = &self.target {
            unsafe {
                rt.SetDpi(self.dpi, self.dpi);
                rt.Resize(&D2D_SIZE_U {
                    width: phys_w.max(1),
                    height: phys_h.max(1),
                })
                .is_err()
            }
        } else {
            false
        };
        if resize_failed {
            self.target = None;
        }
    }

    fn ensure_target(&mut self, hwnd: HWND, phys_w: u32, phys_h: u32) -> Result<()> {
        if self.target.is_some() {
            return Ok(());
        }
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            },
            dpiX: self.dpi,
            dpiY: self.dpi,
            ..Default::default()
        };
        let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd,
            pixelSize: D2D_SIZE_U {
                width: phys_w.max(1),
                height: phys_h.max(1),
            },
            presentOptions: D2D1_PRESENT_OPTIONS_NONE,
        };
        let rt = unsafe { self.d2d.CreateHwndRenderTarget(&props, &hwnd_props)? };
        unsafe {
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE);
        }
        self.target = Some(rt);
        Ok(())
    }

    pub(crate) fn paint(
        &mut self,
        hwnd: HWND,
        phys_w: u32,
        phys_h: u32,
        model: &UiModel,
    ) -> Result<()> {
        for attempt in 0..2 {
            self.ensure_target(hwnd, phys_w, phys_h)?;
            let rt = self.target.as_ref().unwrap();
            let base: ID2D1RenderTarget = windows::core::Interface::cast(rt)?;
            unsafe {
                base.BeginDraw();
                let draw_res = paint_scene(&self.d2d, &base, &self.fonts, model);
                let end_res = base.EndDraw(None, None);
                match end_res {
                    Ok(()) => return draw_res,
                    Err(e) if e.code() == D2DERR_RECREATE_TARGET => {
                        self.target = None;
                        if attempt == 0 {
                            continue;
                        }
                        return Err(e);
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        Ok(())
    }

    /// Offscreen BGRA render at requested scale (e.g. 1.0 or 1.5) for visual audit tests.
    #[cfg(test)]
    pub(crate) fn render_offscreen_rgba(
        &self,
        scale: f32,
        model: &UiModel,
    ) -> Result<(u32, u32, Vec<u8>)> {
        use windows::Win32::Graphics::Gdi::*;
        struct GdiGuard {
            dc: HDC,
            bmp: HBITMAP,
            old: HGDIOBJ,
        }
        impl Drop for GdiGuard {
            fn drop(&mut self) {
                unsafe {
                    if !self.old.is_invalid() {
                        SelectObject(self.dc, self.old);
                    }
                    if !self.bmp.is_invalid() {
                        let _ = DeleteObject(self.bmp.into());
                    }
                    if !self.dc.is_invalid() {
                        let _ = DeleteDC(self.dc);
                    }
                }
            }
        }
        let w = (WIN_W * scale).round() as u32;
        let h = (WIN_H * scale).round() as u32;
        unsafe {
            let screen_dc = GetDC(None);
            let mem_dc = CreateCompatibleDC(Some(screen_dc));
            let _ = ReleaseDC(None, screen_dc);
            if mem_dc.is_invalid() {
                return Err(windows::core::Error::from_win32());
            }
            let mut guard = GdiGuard {
                dc: mem_dc,
                bmp: HBITMAP::default(),
                old: HGDIOBJ::default(),
            };
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let bmp = CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)?;
            guard.bmp = bmp;
            guard.old = SelectObject(mem_dc, bmp.into());
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: 96.0 * scale,
                dpiY: 96.0 * scale,
                ..Default::default()
            };
            let dc_rt = self.d2d.CreateDCRenderTarget(&props)?;
            let rect = RECT {
                left: 0,
                top: 0,
                right: w as i32,
                bottom: h as i32,
            };
            dc_rt.BindDC(mem_dc, &rect)?;
            let base: ID2D1RenderTarget = windows::core::Interface::cast(&dc_rt)?;
            base.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            base.BeginDraw();
            let draw_res = paint_scene(&self.d2d, &base, &self.fonts, model);
            let end_res = base.EndDraw(None, None);
            draw_res?;
            end_res?;
            let raw = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize);
            let mut rgba = vec![0u8; raw.len()];
            for (dst, src) in rgba.chunks_exact_mut(4).zip(raw.chunks_exact(4)) {
                dst[0] = src[2];
                dst[1] = src[1];
                dst[2] = src[0];
                dst[3] = 255;
            }
            Ok((w, h, rgba))
        }
    }
}

unsafe fn solid(rt: &ID2D1RenderTarget, rgb: u32, a: f32) -> Result<ID2D1SolidColorBrush> {
    rt.CreateSolidColorBrush(&color(rgb, a), None)
}

unsafe fn draw_text(
    rt: &ID2D1RenderTarget,
    fmt: &IDWriteTextFormat,
    text: &str,
    rect: RectF,
    rgb: u32,
    alpha: f32,
) -> Result<()> {
    let localized = crate::i18n::text(text);
    let wide: Vec<u16> = localized.encode_utf16().collect();
    let brush = solid(rt, rgb, alpha)?;
    rt.DrawText(
        &wide,
        fmt,
        &rect.d2d(),
        &brush,
        D2D1_DRAW_TEXT_OPTIONS_CLIP,
        DWRITE_MEASURING_MODE_NATURAL,
    );
    Ok(())
}

unsafe fn draw_diamond(
    d2d: &ID2D1Factory,
    rt: &ID2D1RenderTarget,
    cx: f32,
    cy: f32,
    r: f32,
    fill_rgb: u32,
    fill_a: f32,
    stroke_rgb: Option<(u32, f32, f32)>,
) -> Result<()> {
    let geo = d2d.CreatePathGeometry()?;
    let sink = geo.Open()?;
    sink.BeginFigure(
        windows_numerics::Vector2 { X: cx, Y: cy - r },
        D2D1_FIGURE_BEGIN_FILLED,
    );
    sink.AddLine(windows_numerics::Vector2 { X: cx + r, Y: cy });
    sink.AddLine(windows_numerics::Vector2 { X: cx, Y: cy + r });
    sink.AddLine(windows_numerics::Vector2 { X: cx - r, Y: cy });
    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
    sink.Close()?;
    if fill_a > 0.0 {
        let b = solid(rt, fill_rgb, fill_a)?;
        rt.FillGeometry(&geo, &b, None);
    }
    if let Some((s_rgb, s_a, w)) = stroke_rgb {
        let b = solid(rt, s_rgb, s_a)?;
        rt.DrawGeometry(&geo, &b, w, None);
    }
    Ok(())
}

unsafe fn paint_scene(
    d2d: &ID2D1Factory,
    rt: &ID2D1RenderTarget,
    fonts: &Fonts,
    model: &UiModel,
) -> Result<()> {
    // 1. Background petrol-obsidian gradient
    let stops = [
        D2D1_GRADIENT_STOP {
            position: 0.0,
            color: color(BG_TOP, 1.0),
        },
        D2D1_GRADIENT_STOP {
            position: 0.34,
            color: color(BG_MID, 1.0),
        },
        D2D1_GRADIENT_STOP {
            position: 1.0,
            color: color(BG_BOT, 1.0),
        },
    ];
    let stop_col =
        rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
    let bg_brush = rt.CreateLinearGradientBrush(
        &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
            startPoint: windows_numerics::Vector2 { X: 0.0, Y: 0.0 },
            endPoint: windows_numerics::Vector2 { X: 0.0, Y: WIN_H },
        },
        None,
        &stop_col,
    )?;
    rt.FillRectangle(&RectF::new(0.0, 0.0, WIN_W, WIN_H).d2d(), &bg_brush);

    // 2. Header bar
    let header_bg = solid(rt, BG_BOT, 0.96)?;
    rt.FillRectangle(&RectF::new(0.0, 0.0, WIN_W, HEADER_H).d2d(), &header_bg);
    let gold_deep = solid(rt, GOLD_DEEP, 1.0)?;
    rt.DrawLine(
        windows_numerics::Vector2 {
            X: 0.0,
            Y: HEADER_H - 0.5,
        },
        windows_numerics::Vector2 {
            X: WIN_W,
            Y: HEADER_H - 0.5,
        },
        &gold_deep,
        1.0,
        None,
    );

    // Brand diamond + lockup
    draw_diamond(
        d2d,
        rt,
        25.0,
        23.0,
        6.0,
        GOLD,
        1.0,
        Some((GOLD_BRIGHT, 0.9, 1.0)),
    )?;
    draw_diamond(d2d, rt, 25.0, 23.0, 2.5, GOLD_BRIGHT, 1.0, None)?;
    draw_text(
        rt,
        &fonts.brand,
        "符择",
        RectF::new(38.0, 8.0, 40.0, 30.0),
        GOLD_BRIGHT,
        1.0,
    )?;
    draw_text(
        rt,
        &fonts.brand_sub,
        "FUZE",
        RectF::new(74.0, 9.0, 48.0, 29.0),
        GOLD,
        1.0,
    )?;
    draw_text(
        rt,
        &fonts.brand_sub,
        "·  软件更新",
        RectF::new(118.0, 9.0, 96.0, 29.0),
        MUTED,
        1.0,
    )?;

    // Version badge pill
    if !model.version_badge.is_empty() {
        let badge_r = RectF::new(236.0, 12.0, 168.0, 22.0);
        let pill_bg = solid(rt, 0x0a181e, 1.0)?;
        rt.FillRoundedRectangle(&badge_r.rounded(3.0), &pill_bg);
        rt.DrawRoundedRectangle(&badge_r.rounded(3.0), &gold_deep, 1.0, None);
        draw_text(rt, &fonts.badge, &model.version_badge, badge_r, TEAL, 1.0)?;
    }

    // Header window controls
    draw_window_control(rt, btn_minimize(), ButtonId::Minimize, true, model)?;
    draw_window_control(rt, btn_close(), ButtonId::Close, model.can_close, model)?;

    // 3. 4-step Hextech diamond stepper
    let steps = ["检查版本", "下载更新", "校验文件", "替换重启"];
    let active_step: usize = match model.stage {
        0 | 1 => 0,
        2 => 1,
        3 => 2,
        4 | 5 | 6 => 3,
        _ => 0,
    };
    let xs = [78.0f32, 206.0, 334.0, 462.0];
    let cy = 72.0f32;
    for i in 0..3 {
        let done = i < active_step && (model.error.is_none() || i < active_step);
        let rail = solid(
            rt,
            if done { GOLD } else { STROKE },
            if done { 0.85 } else { 0.9 },
        )?;
        rt.DrawLine(
            windows_numerics::Vector2 {
                X: xs[i] + 10.0,
                Y: cy,
            },
            windows_numerics::Vector2 {
                X: xs[i + 1] - 10.0,
                Y: cy,
            },
            &rail,
            1.5,
            None,
        );
    }
    for (i, label) in steps.iter().enumerate() {
        let is_err = model.error.is_some() && i == active_step;
        let is_done = i < active_step;
        let is_active = i == active_step && model.error.is_none();
        if is_active {
            draw_diamond(d2d, rt, xs[i], cy, 10.0, TEAL, 0.18, None)?;
            draw_diamond(
                d2d,
                rt,
                xs[i],
                cy,
                6.0,
                TEAL,
                1.0,
                Some((GOLD_BRIGHT, 0.85, 1.0)),
            )?;
        } else if is_err {
            draw_diamond(d2d, rt, xs[i], cy, 10.0, RED, 0.22, None)?;
            draw_diamond(
                d2d,
                rt,
                xs[i],
                cy,
                6.0,
                RED,
                1.0,
                Some((GOLD_BRIGHT, 0.7, 1.0)),
            )?;
        } else if is_done {
            draw_diamond(
                d2d,
                rt,
                xs[i],
                cy,
                5.5,
                GOLD,
                1.0,
                Some((GOLD_BRIGHT, 0.8, 1.0)),
            )?;
        } else {
            draw_diamond(
                d2d,
                rt,
                xs[i],
                cy,
                5.0,
                SURFACE,
                1.0,
                Some((STROKE, 1.0, 1.2)),
            )?;
        }
        let text_rgb = if is_err {
            RED
        } else if is_active {
            TEAL
        } else if is_done {
            GOLD_BRIGHT
        } else {
            MUTED
        };
        draw_text(
            rt,
            &fonts.step,
            label,
            RectF::new(xs[i] - 48.0, 82.0, 96.0, 18.0),
            text_rgb,
            1.0,
        )?;
    }

    // 4. Main Status Card
    let card = RectF::new(20.0, 110.0, WIN_W - 40.0, 188.0);
    let card_bg = solid(rt, SURFACE, 0.98)?;
    let border_rgb = if model.error.is_some() {
        RED
    } else if model.stage == 6 {
        GREEN
    } else {
        STROKE
    };
    let card_border = solid(
        rt,
        border_rgb,
        if model.error.is_some() { 0.65 } else { 1.0 },
    )?;
    rt.FillRoundedRectangle(&card.rounded(4.0), &card_bg);
    rt.DrawRoundedRectangle(&card.rounded(4.0), &card_border, 1.0, None);

    // Top 2px accent strip inside card
    let accent_rgb = if model.error.is_some() {
        RED
    } else if model.stage == 6 {
        GREEN
    } else {
        TEAL
    };
    let accent_brush = solid(rt, accent_rgb, 0.9)?;
    rt.FillRectangle(
        &RectF::new(card.x + 3.0, card.y + 1.0, card.w - 6.0, 2.0).d2d(),
        &accent_brush,
    );

    if let Some(err) = &model.error {
        paint_error_card(d2d, rt, fonts, model, err)?;
    } else {
        paint_active_card(rt, fonts, model)?;
    }

    // 5. Bottom Action Footer
    if let Some(err) = &model.error {
        if err.committed_ok {
            draw_text(
                rt,
                &fonts.small,
                "新版已在运行，可放心关闭此更新窗口",
                RectF::new(22.0, 314.0, 340.0, 34.0),
                MUTED,
                1.0,
            )?;
            draw_action_button(
                rt,
                fonts,
                btn_retry(),
                "关闭窗口",
                true,
                true,
                model.hover == Some(ButtonId::Close),
                model.pressed == Some(ButtonId::Close),
            )?;
        } else {
            draw_action_button(
                rt,
                fonts,
                btn_close_fuze(),
                if err.close_busy {
                    "关闭中…"
                } else {
                    "结束 FUZE"
                },
                false,
                !err.close_busy,
                model.hover == Some(ButtonId::CloseFuze),
                model.pressed == Some(ButtonId::CloseFuze),
            )?;
            draw_action_button(
                rt,
                fonts,
                btn_open_folder(),
                "缓存目录",
                false,
                true,
                model.hover == Some(ButtonId::OpenFolder),
                model.pressed == Some(ButtonId::OpenFolder),
            )?;
            draw_action_button(
                rt,
                fonts,
                btn_open_releases(),
                "下载包",
                false,
                true,
                model.hover == Some(ButtonId::OpenReleases),
                model.pressed == Some(ButtonId::OpenReleases),
            )?;
            draw_action_button(
                rt,
                fonts,
                btn_err_close(),
                "关闭",
                false,
                true,
                model.hover == Some(ButtonId::Close),
                model.pressed == Some(ButtonId::Close),
            )?;
            draw_action_button(
                rt,
                fonts,
                btn_retry(),
                &err.retry_label,
                true,
                true,
                model.hover == Some(ButtonId::Retry),
                model.pressed == Some(ButtonId::Retry),
            )?;
        }
    } else {
        draw_text(
            rt,
            &fonts.small,
            &model.footer_hint,
            RectF::new(22.0, 314.0, 372.0, 34.0),
            MUTED,
            1.0,
        )?;
        draw_action_button(
            rt,
            fonts,
            btn_cancel(),
            if model.can_cancel {
                "取消更新"
            } else {
                "正在切换…"
            },
            false,
            model.can_cancel,
            model.hover == Some(ButtonId::Cancel),
            model.pressed == Some(ButtonId::Cancel),
        )?;
    }

    // 6. Crisp outer brushed-gold frame + top shimmer hairline
    let outer = solid(rt, GOLD_DEEP, 1.0)?;
    rt.DrawRectangle(
        &RectF::new(0.5, 0.5, WIN_W - 1.0, WIN_H - 1.0).d2d(),
        &outer,
        1.0,
        None,
    );
    let top_gold = solid(rt, GOLD, 0.55)?;
    rt.DrawLine(
        windows_numerics::Vector2 { X: 1.0, Y: 1.0 },
        windows_numerics::Vector2 {
            X: WIN_W - 1.0,
            Y: 1.0,
        },
        &top_gold,
        1.0,
        None,
    );
    Ok(())
}

unsafe fn paint_active_card(rt: &ID2D1RenderTarget, fonts: &Fonts, model: &UiModel) -> Result<()> {
    draw_text(
        rt,
        &fonts.headline,
        &model.headline,
        RectF::new(38.0, 126.0, 370.0, 26.0),
        GOLD_BRIGHT,
        1.0,
    )?;
    let pct_str = if model.indeterminate {
        "处理中".to_owned()
    } else {
        format!("{:.1}%", (model.fraction.clamp(0.0, 1.0) * 100.0))
    };
    draw_text(
        rt,
        &fonts.pct,
        &pct_str,
        RectF::new(408.0, 126.0, 94.0, 26.0),
        TEAL,
        1.0,
    )?;
    draw_text(
        rt,
        &fonts.small,
        &model.subtitle,
        RectF::new(38.0, 156.0, 464.0, 20.0),
        MUTED,
        1.0,
    )?;

    // Progress bar track
    let track = RectF::new(38.0, 188.0, 464.0, 10.0);
    let track_bg = solid(rt, BG_BOT, 1.0)?;
    let track_border = solid(rt, STROKE, 1.0)?;
    rt.FillRoundedRectangle(&track.rounded(3.0), &track_bg);
    rt.DrawRoundedRectangle(&track.rounded(3.0), &track_border, 1.0, None);

    // Filled progress bar with Hextech teal gradient + shimmer sweep
    let fill_stops = [
        D2D1_GRADIENT_STOP {
            position: 0.0,
            color: color(TEAL_DARK, 1.0),
        },
        D2D1_GRADIENT_STOP {
            position: 1.0,
            color: color(TEAL, 1.0),
        },
    ];
    let fill_col =
        rt.CreateGradientStopCollection(&fill_stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
    let fill_brush = rt.CreateLinearGradientBrush(
        &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
            startPoint: windows_numerics::Vector2 {
                X: track.x,
                Y: track.y,
            },
            endPoint: windows_numerics::Vector2 {
                X: track.x + track.w,
                Y: track.y,
            },
        },
        None,
        &fill_col,
    )?;

    rt.PushAxisAlignedClip(&track.d2d(), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
    if model.indeterminate {
        let seg_w = track.w * 0.34;
        let seg_x = track.x - seg_w + (track.w + seg_w) * model.shimmer_phase;
        let seg = RectF::new(seg_x, track.y, seg_w, track.h);
        rt.FillRoundedRectangle(&seg.rounded(3.0), &fill_brush);
    } else {
        let fill_w = (track.w * model.fraction.clamp(0.0, 1.0)).max(0.0);
        if fill_w > 1.0 {
            let fill_r = RectF::new(track.x, track.y, fill_w, track.h);
            rt.FillRoundedRectangle(&fill_r.rounded(3.0), &fill_brush);
            let sw = 120.0;
            let sx = track.x - sw + (fill_w + sw) * model.shimmer_phase;
            let shim_stops = [
                D2D1_GRADIENT_STOP {
                    position: 0.0,
                    color: color(GOLD_BRIGHT, 0.0),
                },
                D2D1_GRADIENT_STOP {
                    position: 0.5,
                    color: color(GOLD_BRIGHT, 0.34),
                },
                D2D1_GRADIENT_STOP {
                    position: 1.0,
                    color: color(GOLD_BRIGHT, 0.0),
                },
            ];
            let shim_col = rt.CreateGradientStopCollection(
                &shim_stops,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            )?;
            let shim_brush = rt.CreateLinearGradientBrush(
                &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: windows_numerics::Vector2 { X: sx, Y: track.y },
                    endPoint: windows_numerics::Vector2 {
                        X: sx + sw,
                        Y: track.y,
                    },
                },
                None,
                &shim_col,
            )?;
            rt.FillRectangle(&RectF::new(sx, track.y, sw, track.h).d2d(), &shim_brush);
        }
    }
    rt.PopAxisAlignedClip();

    // 3 telemetry pills
    let pill_w = 148.0;
    let gap = 10.0;
    let pills = [
        ("实时速率", model.speed_text.as_str(), TEAL),
        ("本地复用", model.reuse_text.as_str(), GOLD_BRIGHT),
        ("更新线路", model.route_text.as_str(), IVORY),
    ];
    for (idx, (label, value, val_rgb)) in pills.iter().enumerate() {
        let px = 38.0 + idx as f32 * (pill_w + gap);
        let rect = RectF::new(px, 218.0, pill_w, 60.0);
        let bg = solid(rt, PILL_BG, 1.0)?;
        let br = solid(rt, STROKE, 0.9)?;
        rt.FillRoundedRectangle(&rect.rounded(3.0), &bg);
        rt.DrawRoundedRectangle(&rect.rounded(3.0), &br, 1.0, None);
        draw_text(
            rt,
            &fonts.pill_label,
            label,
            RectF::new(px + 12.0, 224.0, pill_w - 24.0, 18.0),
            MUTED,
            1.0,
        )?;
        draw_text(
            rt,
            &fonts.pill_value,
            value,
            RectF::new(px + 12.0, 244.0, pill_w - 24.0, 24.0),
            *val_rgb,
            1.0,
        )?;
    }
    Ok(())
}

unsafe fn paint_error_card(
    d2d: &ID2D1Factory,
    rt: &ID2D1RenderTarget,
    fonts: &Fonts,
    model: &UiModel,
    err: &ErrorModel,
) -> Result<()> {
    draw_diamond(
        d2d,
        rt,
        44.0,
        138.0,
        5.5,
        RED,
        1.0,
        Some((GOLD_BRIGHT, 0.7, 1.0)),
    )?;
    draw_text(
        rt,
        &fonts.headline,
        &err.title,
        RectF::new(56.0, 125.0, 446.0, 26.0),
        GOLD_BRIGHT,
        1.0,
    )?;
    draw_text(
        rt,
        &fonts.body,
        &err.body,
        RectF::new(38.0, 155.0, 464.0, 40.0),
        IVORY,
        0.95,
    )?;

    // Cache preservation / committed / close-FUZE status banner
    let banner = RectF::new(38.0, 202.0, 464.0, 36.0);
    if let Some((notice, ok)) = &err.close_notice {
        let bg = solid(rt, if *ok { GREEN_BG } else { AMBER_BG }, 1.0)?;
        let br = solid(
            rt,
            if *ok { GREEN } else { GOLD_DIM },
            if *ok { 0.55 } else { 0.85 },
        )?;
        rt.FillRoundedRectangle(&banner.rounded(3.0), &bg);
        rt.DrawRoundedRectangle(&banner.rounded(3.0), &br, 1.0, None);
        draw_text(
            rt,
            &fonts.small,
            notice,
            RectF::new(banner.x + 12.0, banner.y, banner.w - 24.0, banner.h),
            if *ok { GREEN } else { GOLD_BRIGHT },
            1.0,
        )?;
    } else if err.committed_ok {
        let bg = solid(rt, GREEN_BG, 1.0)?;
        let br = solid(rt, GREEN, 0.55)?;
        rt.FillRoundedRectangle(&banner.rounded(3.0), &bg);
        rt.DrawRoundedRectangle(&banner.rounded(3.0), &br, 1.0, None);
        draw_text(
            rt,
            &fonts.small,
            "✓ 新版本已成功安装并启动，剩余清理将在下次启动时自动完成",
            RectF::new(banner.x + 12.0, banner.y, banner.w - 24.0, banner.h),
            GREEN,
            1.0,
        )?;
    } else if err.staged_ready {
        let bg = solid(rt, GREEN_BG, 1.0)?;
        let br = solid(rt, GREEN, 0.55)?;
        rt.FillRoundedRectangle(&banner.rounded(3.0), &bg);
        rt.DrawRoundedRectangle(&banner.rounded(3.0), &br, 1.0, None);
        draw_text(
            rt,
            &fonts.small,
            "✓ 新版文件已完整校验并保留在本地，点击「立即重试安装」无需重新下载",
            RectF::new(banner.x + 12.0, banner.y, banner.w - 24.0, banner.h),
            GREEN,
            1.0,
        )?;
    } else {
        let bg = solid(rt, AMBER_BG, 1.0)?;
        let br = solid(rt, GOLD_DIM, 0.85)?;
        rt.FillRoundedRectangle(&banner.rounded(3.0), &bg);
        rt.DrawRoundedRectangle(&banner.rounded(3.0), &br, 1.0, None);
        draw_text(
            rt,
            &fonts.small,
            "ℹ 已下载并通过校验的片段均保留在本地，重试将自动断点续传并切换加速线路",
            RectF::new(banner.x + 12.0, banner.y, banner.w - 24.0, banner.h),
            GOLD_BRIGHT,
            0.95,
        )?;
    }

    // Diagnostic bar + Copy button
    let diag = RectF::new(38.0, 246.0, 464.0, 36.0);
    let diag_bg = solid(rt, BG_BOT, 0.95)?;
    let diag_br = solid(rt, STROKE, 0.85)?;
    rt.FillRoundedRectangle(&diag.rounded(3.0), &diag_bg);
    rt.DrawRoundedRectangle(&diag.rounded(3.0), &diag_br, 1.0, None);
    draw_text(
        rt,
        &fonts.small,
        &err.diag_summary,
        RectF::new(diag.x + 12.0, diag.y, 372.0, diag.h),
        MUTED,
        1.0,
    )?;

    let copy_r = btn_copy_diag();
    let copy_hover = model.hover == Some(ButtonId::CopyDiag);
    let copy_bg = solid(rt, if copy_hover { ELEVATED } else { SURFACE }, 1.0)?;
    let copy_br = solid(rt, if model.copied_flash { GREEN } else { GOLD_DIM }, 0.9)?;
    rt.FillRoundedRectangle(&copy_r.rounded(2.0), &copy_bg);
    rt.DrawRoundedRectangle(&copy_r.rounded(2.0), &copy_br, 1.0, None);
    draw_text(
        rt,
        &fonts.badge,
        if model.copied_flash {
            "已复制"
        } else {
            "复制诊断"
        },
        copy_r,
        if model.copied_flash {
            GREEN
        } else {
            GOLD_BRIGHT
        },
        1.0,
    )?;
    Ok(())
}

unsafe fn draw_window_control(
    rt: &ID2D1RenderTarget,
    rect: RectF,
    id: ButtonId,
    enabled: bool,
    model: &UiModel,
) -> Result<()> {
    let hovered = enabled && model.hover == Some(id);
    if hovered {
        let bg = solid(
            rt,
            if id == ButtonId::Close {
                RED_HOVER
            } else {
                ELEVATED
            },
            1.0,
        )?;
        rt.FillRoundedRectangle(&rect.rounded(2.0), &bg);
    }
    let fg = solid(
        rt,
        if !enabled {
            STROKE
        } else if hovered {
            GOLD_BRIGHT
        } else {
            MUTED
        },
        1.0,
    )?;
    let cx = rect.x + rect.w * 0.5;
    let cy = rect.y + rect.h * 0.5;
    if id == ButtonId::Minimize {
        rt.DrawLine(
            windows_numerics::Vector2 {
                X: cx - 5.0,
                Y: cy + 1.0,
            },
            windows_numerics::Vector2 {
                X: cx + 5.0,
                Y: cy + 1.0,
            },
            &fg,
            1.4,
            None,
        );
    } else {
        rt.DrawLine(
            windows_numerics::Vector2 {
                X: cx - 4.5,
                Y: cy - 4.5,
            },
            windows_numerics::Vector2 {
                X: cx + 4.5,
                Y: cy + 4.5,
            },
            &fg,
            1.4,
            None,
        );
        rt.DrawLine(
            windows_numerics::Vector2 {
                X: cx + 4.5,
                Y: cy - 4.5,
            },
            windows_numerics::Vector2 {
                X: cx - 4.5,
                Y: cy + 4.5,
            },
            &fg,
            1.4,
            None,
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_action_button(
    rt: &ID2D1RenderTarget,
    fonts: &Fonts,
    rect: RectF,
    label: &str,
    primary: bool,
    enabled: bool,
    hovered: bool,
    pressed: bool,
) -> Result<()> {
    let (bg_rgb, br_rgb, fg_rgb) = if !enabled {
        (BG_BOT, STROKE, MUTED)
    } else if primary {
        if pressed {
            (TEAL_DARK, GOLD_BRIGHT, GOLD_BRIGHT)
        } else if hovered {
            (0x16a69f, TEAL, GOLD_BRIGHT)
        } else {
            (TEAL_BTN, TEAL, GOLD_BRIGHT)
        }
    } else if pressed {
        (0x162f3a, GOLD, GOLD_BRIGHT)
    } else if hovered {
        (ELEVATED, GOLD, GOLD_BRIGHT)
    } else {
        (SURFACE, GOLD_DIM, IVORY)
    };
    let bg = solid(rt, bg_rgb, 1.0)?;
    let br = solid(rt, br_rgb, if enabled { 0.95 } else { 0.5 })?;
    rt.FillRoundedRectangle(&rect.rounded(3.0), &bg);
    rt.DrawRoundedRectangle(&rect.rounded(3.0), &br, 1.0, None);
    draw_text(
        rt,
        if primary {
            &fonts.button_bold
        } else {
            &fonts.button
        },
        label,
        rect,
        fg_rgb,
        if enabled { 1.0 } else { 0.55 },
    )?;
    Ok(())
}
