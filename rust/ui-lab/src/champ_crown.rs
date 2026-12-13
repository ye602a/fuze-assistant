//! Frameless Direct2D layered client-anchored Champ Select crown & docked ear tab (Plan A).
//! Never modifies or injects into the League Client; pure non-activating click-through overlay
//! sharing the exact Hextech petrol-obsidian + brushed-gold + Google Sans Flex visual language
//! of the in-game augment crown.
use fuze_worker_host::champ_select::{Hero, View};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Instant,
};
use windows::{
    core::{w, Interface, Result},
    Win32::{
        Foundation::*,
        Graphics::{
            Direct2D::{Common::*, *},
            DirectWrite::*,
            Dxgi::Common::*,
            Gdi::*,
        },
        System::{Com::*, LibraryLoader::GetModuleHandleW, Threading::GetCurrentProcessId},
        UI::{HiDpi::*, WindowsAndMessaging::*},
    },
};

static GOOGLE_SANS_FLEX_BYTES: &[u8] = include_bytes!("../ui/assets/fonts/GoogleSansFlex.ttf");

// Riot-native Hextech palette (shared 1:1 with in-game crown in direct.rs)
const GOLD: u32 = 0xc89b3c;
const GOLD_BRIGHT: u32 = 0xf5e8c8;
const GOLD_DEEP: u32 = 0x785a28;
const TEXT: u32 = 0xedf4f6;
const MUTED: u32 = 0x8ea2ab;
const CYAN: u32 = 0x28d4c5;
const CORAL: u32 = 0xd4746a;

const ANIM_TIMER: usize = 81;
const TRACK_TIMER: usize = 82;
const ANIM_MS: f32 = 340.0;
const STAGGER_MS: f32 = 55.0;
const EAR_W_LOG: f32 = 30.0;
const EAR_H_LOG: f32 = 114.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DockSide {
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClientViewport {
    pub rect: RECT,
    pub foreground_ok: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DockPlacement {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub side: DockSide,
    /// True when the chosen outer side fits the wing cleanly without overlapping the client.
    pub fits_outside: bool,
}

/// Classify a champion's ARAM tier letter (`S`/`A`/`B`/`C`) consistently across
/// the Choice Crown, Top Bench Ribbon, and Docked Client Wing.
pub fn hero_tier_letter(tier: Option<u64>, win: Option<f64>) -> &'static str {
    if let Some(t) = tier.filter(|&v| v > 0) {
        return match t {
            1 => "S",
            2 => "A",
            3 => "B",
            _ => "C",
        };
    }
    match win {
        Some(w) if w >= 0.535 => "S",
        Some(w) if w >= 0.510 => "A",
        Some(w) if w >= 0.485 => "B",
        Some(_) => "C",
        None => "B",
    }
}

fn tier_palette(letter: &str) -> (u32, u32, u32, u32) {
    // (letter_fg, fill_bg, border_top, border_bot)
    match letter {
        "S" => (0xfff3d1, 0x1a160c, 0xf5e8c8, 0xc89b3c),
        "A" => (0x4df2e4, 0x071e20, 0x6bf0e5, 0x1ca89c),
        "C" => (0xf09288, 0x1d1114, 0xd4746a, 0x7a3834),
        _ => (0xdce6ec, 0x0e1b21, 0x98adb8, 0x4f646e),
    }
}

fn win_bar_ratio(rate: f64) -> f32 {
    (((rate - 0.35) / 0.35) as f32).clamp(0.05, 1.0)
}

fn rect_f(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}

fn color_a(rgb: u32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((rgb >> 16) & 255) as f32 / 255.,
        g: ((rgb >> 8) & 255) as f32 / 255.,
        b: (rgb & 255) as f32 / 255.,
        a: a.clamp(0., 1.),
    }
}

fn ease_out_cubic(t: f32) -> f32 {
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

/// Normalized horizontal card centers for 2-pick and 3-pick inside the 16:9 League Client.
pub fn choice_card_centers(count: usize) -> &'static [f32] {
    match count {
        2 => &[0.4144, 0.5843],
        3 => &[0.3220, 0.5000, 0.6780],
        _ => &[],
    }
}

/// Exact 1280x720 CSS bench slot center matching `bench_strip.rs`, placed cleanly BELOW
/// the 50x50 portraits (`y = 10..60`) at `y = 62..79` with zero portrait overlap and a
/// crisp 2px seam above `[抢]` buttons (`y = 81..101`).
pub fn bench_pill_bounds(slot: usize, cw: f32, ch: f32) -> (f32, f32, f32, f32) {
    let center_1280 = 378.0 + (slot as f32 * 528.0) / 9.0;
    let cx = center_1280 / 1280.0 * cw;
    let w = (46.0 / 1280.0 * cw).max(38.0);
    let y = 62.0 / 720.0 * ch;
    let h = (17.0 / 720.0 * ch).max(15.0);
    (cx - w * 0.5, y, w, h)
}

/// Exact 1280x720 CSS bounds for the Left 5-Ally portrait bottom-rim winrate micro-badge.
/// Straddles the very bottom rim of each circular portrait (`cx = 85`, `y_bot = 166 + slot * 78.75`)
/// so it never covers hero faces, summoner spells, names, `< 8` countdown, or post-lock `⇄` swap icons.
pub fn ally_badge_bounds(slot: usize, cw: f32, ch: f32) -> (f32, f32, f32, f32) {
    let cx = 85.0 / 1280.0 * cw;
    let w = (46.0 / 1280.0 * cw).max(38.0);
    let y = (155.0 + slot as f32 * 78.75) / 720.0 * ch;
    let h = (16.5 / 720.0 * ch).max(14.5);
    (cx - w * 0.5, y, w, h)
}

/// Exact 1280x720 CSS bounds for the Top-Left Team Overview Header (`我方均胜率` + optional comp tag)
/// tucked into the empty dark header band above Ally Slot 0 and left of `可用` (`x < 285`).
pub fn team_header_bounds(has_comp: bool, cw: f32, ch: f32) -> (f32, f32, f32, f32) {
    let x = 18.0 / 1280.0 * cw;
    let y = 42.0 / 720.0 * ch;
    let w = (if has_comp { 256.0 } else { 138.0 }) / 1280.0 * cw;
    let h = 32.0 / 720.0 * ch;
    (x, y, w, h)
}

/// Shared physical (desired, minimum) docked-wing widths for a given DPI scale factor,
/// used identically by both `ChampCrownOverlay` (ear tab) and `game_windows::Panel` (wing).
pub fn unified_dock_widths(scale: f32) -> (i32, i32) {
    let s = scale.clamp(1.0, 2.5);
    ((380.0 * s).round() as i32, (340.0 * s).round() as i32)
}

/// Compute the magnetic docked wing placement flush against whichever outer side of the
/// League Client has enough clean space on its monitor work area without overlapping the client.
pub fn dock_rect_for_client(
    client: RECT,
    work: RECT,
    desired_width: i32,
    min_width: i32,
) -> DockPlacement {
    let gap = (((client.right - client.left) as f32 * 0.008).round() as i32).clamp(6, 12);
    let work_w = (work.right - work.left).max(320);
    let work_h = (work.bottom - work.top).max(420);
    let min_w = min_width.clamp(300, (work_w - 24).max(300));
    let want_w = desired_width.clamp(min_w, (work_w - 24).max(min_w));
    let h = (client.bottom - client.top).clamp(420, work_h);
    let y = client.top.clamp(work.top, (work.bottom - h).max(work.top));
    let space_right = work.right - (client.right + gap);
    let space_left = (client.left - gap) - work.left;
    let (x, w, side, fits_outside) = if space_right >= want_w {
        (client.right + gap, want_w, DockSide::Right, true)
    } else if space_left >= want_w {
        (client.left - gap - want_w, want_w, DockSide::Left, true)
    } else if space_right >= min_w && space_right >= space_left {
        (client.right + gap, space_right, DockSide::Right, true)
    } else if space_left >= min_w {
        (
            client.left - gap - space_left,
            space_left,
            DockSide::Left,
            true,
        )
    } else if space_right >= space_left {
        (
            (work.right - want_w).max(work.left),
            want_w,
            DockSide::Right,
            false,
        )
    } else {
        (work.left, want_w, DockSide::Left, false)
    };
    DockPlacement {
        x,
        y,
        width: w,
        height: h,
        side,
        fits_outside,
    }
}

/// Validate a candidate `RCLIENT` HWND and compute its screen-space 16:9 client rect.
unsafe fn valid_rclient_rect(hwnd: HWND) -> Option<RECT> {
    if hwnd.0.is_null()
        || !IsWindow(Some(hwnd)).as_bool()
        || !IsWindowVisible(hwnd).as_bool()
        || IsIconic(hwnd).as_bool()
    {
        return None;
    }
    let mut class = [0u16; 32];
    let len = GetClassNameW(hwnd, &mut class) as usize;
    let rclient = [
        'R' as u16, 'C' as u16, 'L' as u16, 'I' as u16, 'E' as u16, 'N' as u16, 'T' as u16,
    ];
    if len != rclient.len() || class[..len] != rclient {
        return None;
    }
    let mut client = RECT::default();
    if GetClientRect(hwnd, &mut client).is_err() {
        return None;
    }
    let w = client.right - client.left;
    let h = client.bottom - client.top;
    if w < 640 || h < 360 || (i64::from(w) * 9 - i64::from(h) * 16).abs() > i64::from(w) / 8 + 32 {
        return None;
    }
    let mut tl = POINT {
        x: client.left,
        y: client.top,
    };
    let mut br = POINT {
        x: client.right,
        y: client.bottom,
    };
    if !ClientToScreen(hwnd, &mut tl).as_bool() || !ClientToScreen(hwnd, &mut br).as_bool() {
        return None;
    }
    Some(RECT {
        left: tl.x,
        top: tl.y,
        right: br.x,
        bottom: br.y,
    })
}

/// Inspect the live League Client (`RCLIENT`) window geometry and foreground eligibility.
/// Enumerates all top-level windows so hidden/helper `RCLIENT` windows (common on WeGame/Tencent
/// clients) never shadow the visible 16:9 LeagueClientUx window.
pub unsafe fn active_client_viewport() -> Option<ClientViewport> {
    struct Search {
        best: Option<(HWND, RECT, bool, i64)>,
    }
    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
        let search = &mut *(lparam.0 as *mut Search);
        if let Some(rect) = valid_rclient_rect(hwnd) {
            let mut title_buf = [0u16; 64];
            let tlen = GetWindowTextW(hwnd, &mut title_buf) as usize;
            let title = String::from_utf16_lossy(&title_buf[..tlen]);
            let preferred = title.eq_ignore_ascii_case("League of Legends") || title == "英雄联盟";
            let area = i64::from(rect.right - rect.left) * i64::from(rect.bottom - rect.top);
            let replace = match search.best {
                None => true,
                Some((_, _, prev_pref, prev_area)) => {
                    (preferred && !prev_pref) || (preferred == prev_pref && area > prev_area)
                }
            };
            if replace {
                search.best = Some((hwnd, rect, preferred, area));
            }
        }
        windows::core::BOOL(1)
    }
    let mut search = Search { best: None };
    let _ = EnumWindows(Some(enum_cb), LPARAM(&mut search as *mut Search as isize));
    let (hwnd, rect, _, _) = search.best?;
    let fg = GetForegroundWindow();
    let foreground_ok = if fg == hwnd {
        true
    } else if !fg.0.is_null() {
        let mut fg_pid = 0u32;
        let mut client_pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut fg_pid));
        GetWindowThreadProcessId(hwnd, Some(&mut client_pid));
        fg_pid == GetCurrentProcessId() || (client_pid != 0 && fg_pid == client_pid)
    } else {
        false
    };
    Some(ClientViewport {
        rect,
        foreground_ok,
    })
}

pub unsafe fn monitor_work_area_for(rect: RECT) -> RECT {
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let pt = POINT {
        x: (rect.left + rect.right) / 2,
        y: (rect.top + rect.bottom) / 2,
    };
    if GetMonitorInfoW(MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST), &mut info).as_bool() {
        info.rcWork
    } else {
        RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        }
    }
}

struct EmbeddedFont {
    factory5: IDWriteFactory5,
    loader: IDWriteInMemoryFontFileLoader,
    collection: IDWriteFontCollection,
}
impl Drop for EmbeddedFont {
    fn drop(&mut self) {
        unsafe {
            let _ = self.factory5.UnregisterFontFileLoader(&self.loader);
        }
    }
}
unsafe fn load_google_sans_flex(dw: &IDWriteFactory) -> Option<EmbeddedFont> {
    let factory5: IDWriteFactory5 = dw.cast().ok()?;
    let loader = factory5.CreateInMemoryFontFileLoader().ok()?;
    factory5.RegisterFontFileLoader(&loader).ok()?;
    let build = (|| -> Result<IDWriteFontCollection> {
        let file = loader.CreateInMemoryFontFileReference(
            dw,
            GOOGLE_SANS_FLEX_BYTES.as_ptr().cast(),
            GOOGLE_SANS_FLEX_BYTES.len() as u32,
            None,
        )?;
        let builder = factory5.CreateFontSetBuilder()?;
        builder.AddFontFile(&file)?;
        let set = builder.CreateFontSet()?;
        let col1 = factory5.CreateFontCollectionFromFontSet(&set)?;
        col1.cast()
    })();
    match build {
        Ok(collection) => Some(EmbeddedFont {
            factory5,
            loader,
            collection,
        }),
        Err(_) => {
            let _ = factory5.UnregisterFontFileLoader(&loader);
            None
        }
    }
}

struct LayeredDib {
    mem_dc: HDC,
    bitmap: HBITMAP,
    old_obj: HGDIOBJ,
    #[cfg_attr(not(test), allow(dead_code))]
    bits: *mut u8,
    width: u32,
    height: u32,
}
impl LayeredDib {
    unsafe fn new(width: u32, height: u32) -> Result<Self> {
        let screen_dc = GetDC(None);
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        let _ = ReleaseDC(None, screen_dc);
        if mem_dc.is_invalid() {
            return Err(E_FAIL.into());
        }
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
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let bitmap = match CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
        {
            Ok(b) => b,
            Err(e) => {
                let _ = DeleteDC(mem_dc);
                return Err(e);
            }
        };
        let old_obj = SelectObject(mem_dc, bitmap.into());
        if old_obj.is_invalid() {
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(mem_dc);
            return Err(E_FAIL.into());
        }
        Ok(Self {
            mem_dc,
            bitmap,
            old_obj,
            bits: bits.cast(),
            width,
            height,
        })
    }
}
impl Drop for LayeredDib {
    fn drop(&mut self) {
        unsafe {
            let _ = SelectObject(self.mem_dc, self.old_obj);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.mem_dc);
        }
    }
}

struct LayeredBuffer {
    dib: LayeredDib,
    dc_target: ID2D1DCRenderTarget,
}
impl LayeredBuffer {
    unsafe fn new(factory: &ID2D1Factory, width: u32, height: u32) -> Result<Self> {
        let dib = LayeredDib::new(width, height)?;
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.,
            dpiY: 96.,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let dc_target = factory.CreateDCRenderTarget(&props)?;
        Ok(Self { dib, dc_target })
    }
}

unsafe fn chamfered_path(
    factory: &ID2D1Factory,
    area: D2D_RECT_F,
    chamfer: f32,
) -> Result<ID2D1PathGeometry> {
    let path = factory.CreatePathGeometry()?;
    let sink = path.Open()?;
    let c = chamfer
        .min((area.right - area.left) * 0.45)
        .min((area.bottom - area.top) * 0.45)
        .max(0.);
    let (l, t, r, b) = (area.left, area.top, area.right, area.bottom);
    sink.BeginFigure(
        windows_numerics::Vector2 { X: l + c, Y: t },
        D2D1_FIGURE_BEGIN_FILLED,
    );
    for (x, y) in [
        (r - c, t),
        (r, t + c),
        (r, b - c),
        (r - c, b),
        (l + c, b),
        (l, b - c),
        (l, t + c),
    ] {
        sink.AddLine(windows_numerics::Vector2 { X: x, Y: y });
    }
    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
    sink.Close()?;
    Ok(path)
}

unsafe fn diamond_path(
    factory: &ID2D1Factory,
    cx: f32,
    cy: f32,
    radius: f32,
) -> Result<ID2D1PathGeometry> {
    let path = factory.CreatePathGeometry()?;
    let sink = path.Open()?;
    sink.BeginFigure(
        windows_numerics::Vector2 {
            X: cx,
            Y: cy - radius,
        },
        D2D1_FIGURE_BEGIN_FILLED,
    );
    for (x, y) in [(cx + radius, cy), (cx, cy + radius), (cx - radius, cy)] {
        sink.AddLine(windows_numerics::Vector2 { X: x, Y: y });
    }
    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
    sink.Close()?;
    Ok(path)
}

unsafe fn pointer_up_path(
    factory: &ID2D1Factory,
    cx: f32,
    base_y: f32,
    half_w: f32,
    height: f32,
) -> Result<ID2D1PathGeometry> {
    let path = factory.CreatePathGeometry()?;
    let sink = path.Open()?;
    sink.BeginFigure(
        windows_numerics::Vector2 {
            X: cx - half_w,
            Y: base_y,
        },
        D2D1_FIGURE_BEGIN_FILLED,
    );
    sink.AddLine(windows_numerics::Vector2 {
        X: cx,
        Y: base_y - height,
    });
    sink.AddLine(windows_numerics::Vector2 {
        X: cx + half_w,
        Y: base_y,
    });
    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
    sink.Close()?;
    Ok(path)
}

unsafe fn linear_gradient_v(
    target: &ID2D1RenderTarget,
    top: f32,
    bottom: f32,
    stops: &[(f32, u32, f32)],
) -> Result<ID2D1LinearGradientBrush> {
    let d2d_stops: Vec<D2D1_GRADIENT_STOP> = stops
        .iter()
        .map(|&(pos, rgb, a)| D2D1_GRADIENT_STOP {
            position: pos,
            color: color_a(rgb, a),
        })
        .collect();
    let coll =
        target.CreateGradientStopCollection(&d2d_stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
    target.CreateLinearGradientBrush(
        &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
            startPoint: windows_numerics::Vector2 { X: 0., Y: top },
            endPoint: windows_numerics::Vector2 { X: 0., Y: bottom },
        },
        None,
        &coll,
    )
}

unsafe fn client_animations_enabled() -> bool {
    let mut enabled: i32 = 1;
    SystemParametersInfoW(
        SPI_GETCLIENTAREAANIMATION,
        0,
        Some((&mut enabled as *mut i32).cast()),
        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
    )
    .is_err()
        || enabled != 0
}

#[derive(Clone, PartialEq)]
struct ChoiceItem {
    id: u32,
    name: String,
    tier: &'static str,
    win: Option<f64>,
    pick: Option<f64>,
}

#[derive(Clone, PartialEq)]
struct BenchItem {
    id: u32,
    tier: &'static str,
    win: Option<f64>,
    upgrade: bool,
}

#[derive(Clone, PartialEq)]
struct AllyBadge {
    id: u32,
    tier: &'static str,
    win: f64,
    is_local: bool,
}

#[derive(Clone, PartialEq, Default)]
struct CrownSnapshot {
    choices: Vec<ChoiceItem>,
    bench_slots: Vec<BenchItem>,
    allies: Vec<Option<AllyBadge>>,
    team_avg_win: Option<f64>,
    comp_advice: Option<(String, bool)>,
    show_ear_tab: bool,
}

struct Formats {
    tier_letter: IDWriteTextFormat,
    hero_name: IDWriteTextFormat,
    verdict_zh: IDWriteTextFormat,
    win_rate: IDWriteTextFormat,
    delta_num: IDWriteTextFormat,
    pick_zh: IDWriteTextFormat,
    insight_zh: IDWriteTextFormat,
    bench_tier: IDWriteTextFormat,
    bench_win: IDWriteTextFormat,
    header_zh: IDWriteTextFormat,
    header_num: IDWriteTextFormat,
    header_comp: IDWriteTextFormat,
    ear_zh: IDWriteTextFormat,
    ear_arrow: IDWriteTextFormat,
}

struct NativeState {
    factory: ID2D1Factory,
    dw: IDWriteFactory,
    _font: Option<EmbeddedFont>,
    formats: Formats,
    canvas_hwnd: HWND,
    ear_hwnd: HWND,
    canvas_buf: Option<LayeredBuffer>,
    ear_buf: Option<LayeredBuffer>,
    snapshot: CrownSnapshot,
    active: bool,
    last_client: Option<RECT>,
    ear_side: DockSide,
    anim_started: Option<Instant>,
    expand_requested: Arc<AtomicBool>,
}

impl NativeState {
    unsafe fn new(expand_requested: Arc<AtomicBool>) -> Result<Self> {
        let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let font = load_google_sans_flex(&dw);
        let make_latin = |size: f32, weight: DWRITE_FONT_WEIGHT| -> Result<IDWriteTextFormat> {
            let fmt = if let Some(ref f) = font {
                dw.CreateTextFormat(
                    w!("Google Sans Flex"),
                    &f.collection,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("en-us"),
                )?
            } else {
                dw.CreateTextFormat(
                    w!("Segoe UI"),
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("en-us"),
                )?
            };
            fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            Ok(fmt)
        };
        let make_zh = |size: f32,
                       weight: DWRITE_FONT_WEIGHT,
                       align: DWRITE_TEXT_ALIGNMENT|
         -> Result<IDWriteTextFormat> {
            let fmt = dw.CreateTextFormat(
                w!("Microsoft YaHei UI"),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!("zh-cn"),
            )?;
            fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            fmt.SetTextAlignment(align)?;
            fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            Ok(fmt)
        };
        // Heavy breaking-out S/A/B/C matching in-game v0.9.3 crown (ratio ~2.18x over radius 16.5)
        let tier_letter = make_latin(36.0, DWRITE_FONT_WEIGHT_BLACK)?;
        tier_letter.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
        tier_letter.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;

        let hero_name = make_zh(11.5, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?;
        let verdict_zh = make_zh(
            9.5,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
        )?;

        let win_rate = make_latin(18.5, DWRITE_FONT_WEIGHT_BOLD)?;
        win_rate.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;

        let delta_num = make_latin(10.5, DWRITE_FONT_WEIGHT_BOLD)?;
        delta_num.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;

        let pick_zh = make_zh(
            9.5,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
        )?;
        let insight_zh = make_zh(
            9.5,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;

        // Top bench micro-badge: identical 9.5px Google Sans Flex family for 0.00px baseline alignment
        let bench_tier = make_latin(9.5, DWRITE_FONT_WEIGHT_BLACK)?;
        bench_tier.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
        bench_tier.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;

        let bench_win = make_latin(9.5, DWRITE_FONT_WEIGHT_BOLD)?;
        bench_win.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
        bench_win.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;

        let header_zh = make_zh(
            10.5,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        )?;
        let header_num = make_latin(13.0, DWRITE_FONT_WEIGHT_BOLD)?;
        header_num.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
        header_num.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        let header_comp = make_zh(
            10.0,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        )?;

        let ear_zh = make_zh(11.5, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER)?;
        let ear_arrow = make_latin(16.0, DWRITE_FONT_WEIGHT_BOLD)?;
        ear_arrow.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
        ear_arrow.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;

        Ok(Self {
            factory,
            dw,
            _font: font,
            formats: Formats {
                tier_letter,
                hero_name,
                verdict_zh,
                win_rate,
                delta_num,
                pick_zh,
                insight_zh,
                bench_tier,
                bench_win,
                header_zh,
                header_num,
                header_comp,
                ear_zh,
                ear_arrow,
            },
            canvas_hwnd: HWND::default(),
            ear_hwnd: HWND::default(),
            canvas_buf: None,
            ear_buf: None,
            snapshot: CrownSnapshot::default(),
            active: false,
            last_client: None,
            ear_side: DockSide::Left,
            anim_started: None,
            expand_requested,
        })
    }

    fn anim_progress(&self, index: usize) -> f32 {
        let Some(started) = self.anim_started else {
            return 1.0;
        };
        let elapsed = started.elapsed().as_secs_f32() * 1000.0;
        let local = (elapsed - index as f32 * STAGGER_MS).max(0.0);
        ease_out_cubic(local / ANIM_MS)
    }

    fn has_active_anim(&self) -> bool {
        let Some(started) = self.anim_started else {
            return false;
        };
        let total = ANIM_MS + STAGGER_MS * self.snapshot.choices.len().saturating_sub(1) as f32;
        started.elapsed().as_secs_f32() * 1000.0 < total
    }

    unsafe fn draw_canvas(&mut self, width: u32, height: u32) -> Result<()> {
        let recreate = self
            .canvas_buf
            .as_ref()
            .is_none_or(|b| b.dib.width != width || b.dib.height != height);
        if recreate {
            self.canvas_buf = Some(LayeredBuffer::new(&self.factory, width, height)?);
        }
        let buf = self.canvas_buf.as_mut().unwrap();
        let sub = RECT {
            left: 0,
            top: 0,
            right: width as i32,
            bottom: height as i32,
        };
        buf.dc_target.BindDC(buf.dib.mem_dc, &sub)?;
        let target: ID2D1RenderTarget = buf.dc_target.cast()?;
        target.BeginDraw();
        target.SetTransform(&windows_numerics::Matrix3x2::identity());
        target.Clear(Some(&D2D1_COLOR_F {
            r: 0.,
            g: 0.,
            b: 0.,
            a: 0.,
        }));
        // Draw in 1280x720 logical client space scaled cleanly to actual client pixel dimensions!
        let scale = width as f32 / 1280.0;
        let ch = height as f32 / scale.max(0.1);
        target.SetTransform(&windows_numerics::Matrix3x2 {
            M11: scale,
            M12: 0.,
            M21: 0.,
            M22: scale,
            M31: 0.,
            M32: 0.,
        });
        let draw_res = self.paint_client_overlay(&target, 1280.0, ch);
        let end_res = target.EndDraw(None, None);
        if draw_res.is_err() || end_res.is_err() {
            if end_res
                .as_ref()
                .err()
                .is_some_and(|e| e.code() == D2DERR_RECREATE_TARGET)
            {
                self.canvas_buf = None;
            }
            return draw_res.and(end_res);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_diamond_tier(
        &self,
        target: &ID2D1RenderTarget,
        cx: f32,
        cy: f32,
        radius: f32,
        letter: &str,
        fg: u32,
        fill: u32,
        border_top: u32,
        border_bot: u32,
        alpha: f32,
        glow: bool,
    ) -> Result<()> {
        if glow {
            for (dr, a) in [(3.2, 0.14), (1.6, 0.28)] {
                let path = diamond_path(&self.factory, cx, cy, radius + dr)?;
                let b = target.CreateSolidColorBrush(&color_a(border_top, a * alpha), None)?;
                target.DrawGeometry(&path, &b, 1.4, None);
            }
        }
        let outer = diamond_path(&self.factory, cx, cy, radius)?;
        let fill_b = target.CreateSolidColorBrush(&color_a(fill, 0.96 * alpha), None)?;
        target.FillGeometry(&outer, &fill_b, None);
        if let Ok(grad) = linear_gradient_v(
            target,
            cy - radius,
            cy + radius,
            &[(0.0, border_top, alpha), (1.0, border_bot, alpha)],
        ) {
            target.DrawGeometry(&outer, &grad, 2.0, None);
        } else {
            let bd_b = target.CreateSolidColorBrush(&color_a(border_top, alpha), None)?;
            target.DrawGeometry(&outer, &bd_b, 2.0, None);
        }
        if radius >= 12.0 {
            let inner = diamond_path(&self.factory, cx, cy, radius - 3.4)?;
            let inner_b = target.CreateSolidColorBrush(&color_a(border_top, 0.36 * alpha), None)?;
            target.DrawGeometry(&inner, &inner_b, 0.85, None);
        }
        // 8-direction obsidian cutout halo + breaking-out Google Sans Flex Black letter (1:1 v0.9.3)
        let letter_w: Vec<u16> = letter.encode_utf16().collect();
        let box_r = radius + 18.0;
        let halo = 1.35;
        let diag = halo * 0.72;
        let halo_b = target.CreateSolidColorBrush(&color_a(0x040b0e, 0.94 * alpha), None)?;
        for (ox, oy) in [
            (-halo, 0.0),
            (halo, 0.0),
            (0.0, -halo),
            (0.0, halo),
            (-diag, -diag),
            (diag, -diag),
            (-diag, diag),
            (diag, diag),
        ] {
            target.DrawText(
                &letter_w,
                &self.formats.tier_letter,
                &rect_f(
                    cx - box_r + ox,
                    cy - box_r - 0.5 + oy,
                    box_r * 2.0,
                    box_r * 2.0,
                ),
                &halo_b,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
        let fg_b = target.CreateSolidColorBrush(&color_a(fg, alpha), None)?;
        target.DrawText(
            &letter_w,
            &self.formats.tier_letter,
            &rect_f(cx - box_r, cy - box_r - 0.5, box_r * 2.0, box_r * 2.0),
            &fg_b,
            D2D1_DRAW_TEXT_OPTIONS_NONE,
            DWRITE_MEASURING_MODE_NATURAL,
        );
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_micro_badge(
        &self,
        target: &ID2D1RenderTarget,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        tier: &str,
        win: f64,
        gold_highlight: bool,
    ) -> Result<()> {
        let (fg, bg, btop, bbot) = tier_palette(tier);
        let is_gold = tier == "S" || gold_highlight;
        let pill = chamfered_path(&self.factory, rect_f(x, y, w, h), 3.0)?;
        let bg_brush = target.CreateSolidColorBrush(
            &color_a(if tier == "S" { 0x16140c } else { bg }, 0.94),
            None,
        )?;
        target.FillGeometry(&pill, &bg_brush, None);
        let border_stops = if is_gold {
            [(0.0, GOLD_BRIGHT, 0.96), (1.0, GOLD, 0.90)]
        } else {
            [(0.0, btop, 0.88), (1.0, bbot, 0.78)]
        };
        if let Ok(border_grad) = linear_gradient_v(target, y, y + h, &border_stops) {
            target.DrawGeometry(&pill, &border_grad, if is_gold { 1.15 } else { 0.85 }, None);
        } else {
            let border_b = target.CreateSolidColorBrush(
                &color_a(if is_gold { GOLD_BRIGHT } else { btop }, 0.90),
                None,
            )?;
            target.DrawGeometry(&pill, &border_b, if is_gold { 1.15 } else { 0.85 }, None);
        }

        // Measure exact glyph widths via DirectWrite TextLayout so [S] + [gap] + [56%]
        // sits optically centered inside the pill with symmetric left/right & top/bottom margins
        let tier_w: Vec<u16> = tier.encode_utf16().collect();
        let win_s = format!("{:.0}%", win * 100.0);
        let win_w: Vec<u16> = win_s.encode_utf16().collect();
        let tier_layout = self
            .dw
            .CreateTextLayout(&tier_w, &self.formats.bench_tier, w, h)?;
        let win_layout = self
            .dw
            .CreateTextLayout(&win_w, &self.formats.bench_win, w, h)?;
        let mut tier_m = DWRITE_TEXT_METRICS::default();
        let mut win_m = DWRITE_TEXT_METRICS::default();
        tier_layout.GetMetrics(&mut tier_m)?;
        win_layout.GetMetrics(&mut win_m)?;
        let inner_gap = 3.5f32;
        let group_w = tier_m.widthIncludingTrailingWhitespace
            + inner_gap
            + win_m.widthIncludingTrailingWhitespace;
        let start_x = x + ((w - group_w) * 0.5).max(3.0);
        let tier_y = y + (h - tier_m.height) * 0.5;
        let win_y = y + (h - win_m.height) * 0.5;

        let tier_b = target.CreateSolidColorBrush(&color_a(fg, 1.0), None)?;
        let text_b = target.CreateSolidColorBrush(
            &color_a(if tier == "S" { GOLD_BRIGHT } else { TEXT }, 0.98),
            None,
        )?;
        target.DrawTextLayout(
            windows_numerics::Vector2 {
                X: start_x,
                Y: tier_y,
            },
            &tier_layout,
            &tier_b,
            D2D1_DRAW_TEXT_OPTIONS_NONE,
        );
        target.DrawTextLayout(
            windows_numerics::Vector2 {
                X: start_x + tier_m.widthIncludingTrailingWhitespace + inner_gap,
                Y: win_y,
            },
            &win_layout,
            &text_b,
            D2D1_DRAW_TEXT_OPTIONS_NONE,
        );
        Ok(())
    }

    unsafe fn draw_team_header(
        &self,
        target: &ID2D1RenderTarget,
        cw: f32,
        ch: f32,
        avg_win: Option<f64>,
    ) -> Result<()> {
        let comp = self
            .snapshot
            .comp_advice
            .as_ref()
            .filter(|(txt, _)| !txt.is_empty());
        let (x, y, w, h) = team_header_bounds(comp.is_some(), cw, ch);
        let bar = chamfered_path(&self.factory, rect_f(x, y, w, h), 5.0)?;
        let fill_stops = [
            (0.0, 0x13262c, 0.94),
            (0.55, 0x09181e, 0.95),
            (1.0, 0x050e13, 0.96),
        ];
        if let Ok(bg_grad) = linear_gradient_v(target, y, y + h, &fill_stops) {
            target.FillGeometry(&bar, &bg_grad, None);
        } else {
            let bg = target.CreateSolidColorBrush(&color_a(0x09181e, 0.95), None)?;
            target.FillGeometry(&bar, &bg, None);
        }
        let bd_stops = [
            (0.0, GOLD_BRIGHT, 0.86),
            (0.5, GOLD, 0.84),
            (1.0, GOLD_DEEP, 0.82),
        ];
        if let Ok(bd_grad) = linear_gradient_v(target, y, y + h, &bd_stops) {
            target.DrawGeometry(&bar, &bd_grad, 1.1, None);
        }
        let cy = y + h * 0.5;
        let gem = diamond_path(&self.factory, x + 13.0, cy, 2.8)?;
        let gold_b = target.CreateSolidColorBrush(&color_a(GOLD_BRIGHT, 0.96), None)?;
        target.FillGeometry(&gem, &gold_b, None);

        let lbl_w: Vec<u16> = "我方均胜率".encode_utf16().collect();
        let lbl_b = target.CreateSolidColorBrush(&color_a(0xb0c2ca, 0.96), None)?;
        target.DrawText(
            &lbl_w,
            &self.formats.header_zh,
            &rect_f(x + 22.0, y, 58.0, h),
            &lbl_b,
            D2D1_DRAW_TEXT_OPTIONS_NONE,
            DWRITE_MEASURING_MODE_NATURAL,
        );

        let (val_s, val_col) = match avg_win {
            Some(rate) => (
                format!("{:.1}%", rate * 100.0),
                if rate >= 0.52 {
                    0x2ec79a
                } else if rate < 0.485 {
                    CORAL
                } else {
                    GOLD_BRIGHT
                },
            ),
            None => ("—".into(), MUTED),
        };
        let val_w: Vec<u16> = val_s.encode_utf16().collect();
        let val_b = target.CreateSolidColorBrush(&color_a(val_col, 1.0), None)?;
        target.DrawText(
            &val_w,
            &self.formats.header_num,
            &rect_f(x + 80.0, y - 0.5, 52.0, h),
            &val_b,
            D2D1_DRAW_TEXT_OPTIONS_NONE,
            DWRITE_MEASURING_MODE_NATURAL,
        );

        if let Some((comp_text, warning)) = comp {
            let sep_x = x + 130.0;
            let sep_b = target.CreateSolidColorBrush(&color_a(0x2b4956, 0.90), None)?;
            target.DrawLine(
                windows_numerics::Vector2 {
                    X: sep_x,
                    Y: y + 7.0,
                },
                windows_numerics::Vector2 {
                    X: sep_x,
                    Y: y + h - 7.0,
                },
                &sep_b,
                1.0,
                None,
            );
            let pill_x = sep_x + 7.0;
            let pill_w = (x + w - 7.0 - pill_x).max(40.0);
            let pill_y = y + 6.0;
            let pill_h = h - 12.0;
            let pr = D2D1_ROUNDED_RECT {
                rect: rect_f(pill_x, pill_y, pill_w, pill_h),
                radiusX: 3.0,
                radiusY: 3.0,
            };
            let (pbg, pbd, pfg) = if *warning {
                (0x261614, 0x945244, 0xf5cba7)
            } else {
                (0x0b2023, 0x226869, 0x7cebe0)
            };
            let pbg_b = target.CreateSolidColorBrush(&color_a(pbg, 0.94), None)?;
            let pbd_b = target.CreateSolidColorBrush(&color_a(pbd, 0.88), None)?;
            let pfg_b = target.CreateSolidColorBrush(&color_a(pfg, 1.0), None)?;
            target.FillRoundedRectangle(&pr, &pbg_b);
            target.DrawRoundedRectangle(&pr, &pbd_b, 0.9, None);
            let cw_u16: Vec<u16> = comp_text.encode_utf16().collect();
            target.DrawText(
                &cw_u16,
                &self.formats.header_comp,
                &rect_f(pill_x + 3.0, pill_y, pill_w - 6.0, pill_h),
                &pfg_b,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
        Ok(())
    }

    unsafe fn paint_client_overlay(
        &self,
        target: &ID2D1RenderTarget,
        cw: f32,
        ch: f32,
    ) -> Result<()> {
        // 0. Top-Left Team Overview Header (`我方均胜率` + optional comp diagnosis; renders if either exists)
        if self.snapshot.team_avg_win.is_some()
            || self
                .snapshot
                .comp_advice
                .as_ref()
                .is_some_and(|(s, _)| !s.is_empty())
        {
            self.draw_team_header(target, cw, ch, self.snapshot.team_avg_win)?;
        }

        // 1. Left 5-Ally Portrait Bottom-Rim Micro-Badges (including local player)
        for (slot, ally) in self.snapshot.allies.iter().take(5).enumerate() {
            let Some(ally) = ally else { continue };
            let (x, y, w, h) = ally_badge_bounds(slot, cw, ch);
            self.draw_micro_badge(target, x, y, w, h, ally.tier, ally.win, ally.is_local)?;
        }

        // 2. Top Bench Micro-Badges (cleanly below 50x50 portraits at y=62..79, zero overlap
        //    with portraits at y=10..60 or `[抢]` buttons at y=81..101)
        for (slot, item) in self.snapshot.bench_slots.iter().take(10).enumerate() {
            let Some(win) = item.win else { continue };
            let (x, y, w, h) = bench_pill_bounds(slot, cw, ch);
            self.draw_micro_badge(target, x, y, w, h, item.tier, win, item.upgrade)?;
        }

        // 3. Center Two-Pick / Three-Pick Choice Crowns (1:1 v0.9.3 Riot Hextech craft)
        let centers = choice_card_centers(self.snapshot.choices.len());
        if centers.is_empty() {
            return Ok(());
        }
        let mut ranked: Vec<(usize, f64)> = self
            .snapshot
            .choices
            .iter()
            .enumerate()
            .filter_map(|(i, c)| c.win.map(|w| (i, w)))
            .collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
        let best_idx = ranked.first().map(|&(i, _)| i);
        let lead_delta = if ranked.len() >= 2 {
            Some(ranked[0].1 - ranked[1].1)
        } else {
            None
        };
        let clear_winner = lead_delta.is_some_and(|d| d >= 0.015);

        // 196px at 1280 => 21.5px clean breathing gap between left/right Choice Crowns
        let card_w = if centers.len() == 2 {
            cw * (196.0 / 1280.0)
        } else {
            cw * (186.0 / 1280.0)
        };
        let card_h = ch * (98.0 / 720.0);
        // True 16:9 2-pick hero card bottom is y = 474; 480 lets the 5.5px pointer kiss y = 474.5
        let base_top_y = ch * (480.0 / 720.0);

        for (i, choice) in self.snapshot.choices.iter().enumerate() {
            let Some(&cx_norm) = centers.get(i) else {
                break;
            };
            let p = self.anim_progress(i);
            let alpha = p;
            let slide_y = (1.0 - p) * 10.0;
            let cx = cw * cx_norm;
            let x0 = cx - card_w * 0.5;
            let y0 = base_top_y + slide_y;
            let is_best = best_idx == Some(i) && clear_winner;
            let is_close = best_idx == Some(i) && !clear_winner && lead_delta.is_some();
            let is_weak = !is_best && choice.win.is_some_and(|w| w < 0.485);

            // 3-layer outer chamfered aura on clear winner (matching v0.9.3 in-game crown)
            if is_best {
                for (expand, a) in [(4.8, 0.07), (2.7, 0.14), (1.1, 0.24)] {
                    let aura = chamfered_path(
                        &self.factory,
                        rect_f(
                            x0 - expand,
                            y0 - expand,
                            card_w + expand * 2.0,
                            card_h + expand * 2.0,
                        ),
                        8.0 + expand * 0.4,
                    )?;
                    let aura_b = target.CreateSolidColorBrush(&color_a(GOLD, a * alpha), None)?;
                    target.FillGeometry(&aura, &aura_b, None);
                }
            }

            // Upward connector pointer kissing the League hero card bottom edge
            let ptr_col = if is_best {
                GOLD_BRIGHT
            } else if is_close {
                CYAN
            } else if is_weak {
                0x8a4844
            } else {
                0x4c6672
            };
            let ptr = pointer_up_path(&self.factory, cx, y0 + 0.5, 6.5, 5.5)?;
            let ptr_b = target.CreateSolidColorBrush(&color_a(ptr_col, 0.92 * alpha), None)?;
            target.FillGeometry(&ptr, &ptr_b, None);

            // Chamfered petrol-obsidian card body with 3-stop vertical gradient fill
            let body = chamfered_path(&self.factory, rect_f(x0, y0, card_w, card_h), 7.5)?;
            let fill_stops = if is_best {
                [
                    (0.0, 0x152b31, 0.96 * alpha),
                    (0.55, 0x09191f, 0.96 * alpha),
                    (1.0, 0x050d11, 0.97 * alpha),
                ]
            } else {
                [
                    (0.0, 0x102026, 0.94 * alpha),
                    (0.55, 0x08141a, 0.95 * alpha),
                    (1.0, 0x050c10, 0.96 * alpha),
                ]
            };
            if let Ok(fill_grad) = linear_gradient_v(target, y0, y0 + card_h, &fill_stops) {
                target.FillGeometry(&body, &fill_grad, None);
            } else {
                let fill_b =
                    target.CreateSolidColorBrush(&color_a(0x09191f, 0.95 * alpha), None)?;
                target.FillGeometry(&body, &fill_b, None);
            }

            // 3-stop brushed-gold / status bevel border
            let border_stops: [(f32, u32, f32); 3] = if is_best {
                [
                    (0.0, GOLD_BRIGHT, 0.98 * alpha),
                    (0.50, GOLD, 0.95 * alpha),
                    (1.0, GOLD_DEEP, 0.92 * alpha),
                ]
            } else if is_close {
                [
                    (0.0, 0x6bf0e5, 0.92 * alpha),
                    (0.50, CYAN, 0.85 * alpha),
                    (1.0, 0x145e5a, 0.85 * alpha),
                ]
            } else if is_weak {
                [
                    (0.0, 0x9b5450, 0.82 * alpha),
                    (0.50, 0x683635, 0.78 * alpha),
                    (1.0, 0x432224, 0.78 * alpha),
                ]
            } else {
                [
                    (0.0, 0x5c7986, 0.82 * alpha),
                    (0.50, 0x34525e, 0.78 * alpha),
                    (1.0, 0x1d313a, 0.78 * alpha),
                ]
            };
            if let Ok(border_grad) = linear_gradient_v(target, y0, y0 + card_h, &border_stops) {
                target.DrawGeometry(&body, &border_grad, if is_best { 1.8 } else { 1.15 }, None);
            }

            // Recessed inner filigree chamfered frame (inset 3.5px)
            let filigree = chamfered_path(
                &self.factory,
                rect_f(x0 + 3.5, y0 + 3.5, card_w - 7.0, card_h - 7.0),
                5.5,
            )?;
            let fil_b = target.CreateSolidColorBrush(
                &color_a(
                    if is_best {
                        GOLD_BRIGHT
                    } else {
                        border_stops[0].1
                    },
                    if is_best { 0.36 } else { 0.22 } * alpha,
                ),
                None,
            )?;
            target.DrawGeometry(&filigree, &fil_b, 0.75, None);

            // Bottom-center diamond jewel balancing the top upward connector
            let jewel = diamond_path(&self.factory, cx, y0 + card_h, 3.0)?;
            let jewel_b = target.CreateSolidColorBrush(&color_a(ptr_col, 0.95 * alpha), None)?;
            target.FillGeometry(&jewel, &jewel_b, None);

            // Left breaking-out Tier Diamond Crest centered vertically in the upper block (y0+10..y0+60)
            let (dfg, dbg, dbtop, dbbot) = tier_palette(choice.tier);
            let dcx = x0 + 28.5;
            let dcy = y0 + 34.5;
            self.draw_diamond_tier(
                target,
                dcx,
                dcy,
                16.0,
                choice.tier,
                dfg,
                dbg,
                dbtop,
                dbbot,
                alpha,
                is_best,
            )?;

            // Symmetric right metrics column (left margin ~12px, right margin = 11px)
            let rx = x0 + 52.0;
            let right_edge = x0 + card_w - 11.0;
            let rw = (right_edge - rx).max(60.0);

            // Row 1 (y0 + 10.0, h = 15.0): Hero name (left) & verdict label (right) on identical center-line
            let hero_w: Vec<u16> = choice.name.encode_utf16().collect();
            let hero_b = target.CreateSolidColorBrush(
                &color_a(if is_best { GOLD_BRIGHT } else { TEXT }, alpha),
                None,
            )?;
            target.DrawText(
                &hero_w,
                &self.formats.hero_name,
                &rect_f(rx, y0 + 10.0, rw - 48.0, 15.0),
                &hero_b,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );

            let (verdict_txt, verdict_col, show_verdict_gem) = if is_best {
                ("本组优选", GOLD_BRIGHT, true)
            } else if is_close {
                ("胜率接近", CYAN, true)
            } else if is_weak {
                ("优先选别张", CORAL, false)
            } else {
                ("", MUTED, false)
            };
            if !verdict_txt.is_empty() {
                let vw: Vec<u16> = verdict_txt.encode_utf16().collect();
                let vb = target.CreateSolidColorBrush(&color_a(verdict_col, alpha), None)?;
                let v_layout =
                    self.dw
                        .CreateTextLayout(&vw, &self.formats.verdict_zh, 66.0, 15.0)?;
                let mut vm = DWRITE_TEXT_METRICS::default();
                let _ = v_layout.GetMetrics(&mut vm);
                target.DrawText(
                    &vw,
                    &self.formats.verdict_zh,
                    &rect_f(right_edge - 66.0, y0 + 10.0, 66.0, 15.0),
                    &vb,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
                if show_verdict_gem {
                    let gem_x = right_edge - vm.widthIncludingTrailingWhitespace - 5.5;
                    let gem = diamond_path(&self.factory, gem_x, y0 + 17.5, 2.2)?;
                    target.FillGeometry(&gem, &vb, None);
                }
            }

            // Row 2 (y0 + 27.0, h = 21.0): Winrate + Delta (left) & Pick rate (right)
            let win_str = choice
                .win
                .map(|w| format!("{:.1}%", w * 100.0))
                .unwrap_or_else(|| "—".into());
            let win_col = if is_best {
                GOLD_BRIGHT
            } else if is_weak {
                0xf09288
            } else {
                TEXT
            };
            let win_w: Vec<u16> = win_str.encode_utf16().collect();
            let win_layout = self
                .dw
                .CreateTextLayout(&win_w, &self.formats.win_rate, rw, 22.0)?;
            let mut win_m = DWRITE_TEXT_METRICS::default();
            let _ = win_layout.GetMetrics(&mut win_m);
            let win_b = target.CreateSolidColorBrush(&color_a(win_col, alpha), None)?;
            target.DrawTextLayout(
                windows_numerics::Vector2 {
                    X: rx,
                    Y: y0 + 26.5,
                },
                &win_layout,
                &win_b,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );

            if let Some(w) = choice.win {
                let delta_pts = (w - 0.50) * 100.0;
                let delta_s = format!("{:+.1}%", delta_pts);
                let delta_col = if delta_pts >= 0.0 { CYAN } else { CORAL };
                let dw_u16: Vec<u16> = delta_s.encode_utf16().collect();
                let db = target.CreateSolidColorBrush(&color_a(delta_col, alpha), None)?;
                let dx = rx + win_m.widthIncludingTrailingWhitespace + 4.5;
                target.DrawText(
                    &dw_u16,
                    &self.formats.delta_num,
                    &rect_f(dx, y0 + 31.0, (right_edge - dx - 34.0).max(20.0), 14.0),
                    &db,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }

            if let Some(pk) = choice.pick {
                let pk_s = format!("选 {:.1}%", pk * 100.0);
                let pk_w: Vec<u16> = pk_s.encode_utf16().collect();
                let pk_b = target.CreateSolidColorBrush(&color_a(MUTED, 0.92 * alpha), None)?;
                target.DrawText(
                    &pk_w,
                    &self.formats.pick_zh,
                    &rect_f(right_edge - 48.0, y0 + 31.5, 48.0, 14.0),
                    &pk_b,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }

            // Row 3 (y0 + 52.5, h = 4.0): Winrate bar with 50% baseline diamond tick
            let bar_y = y0 + 52.5;
            let bar_h = 4.0;
            let track = D2D1_ROUNDED_RECT {
                rect: rect_f(rx, bar_y, rw, bar_h),
                radiusX: 2.0,
                radiusY: 2.0,
            };
            let track_b = target.CreateSolidColorBrush(&color_a(0x162a32, 0.95 * alpha), None)?;
            target.FillRoundedRectangle(&track, &track_b);
            if let Some(w) = choice.win {
                let fw = (rw * win_bar_ratio(w)).max(6.0);
                let fill = D2D1_ROUNDED_RECT {
                    rect: rect_f(rx, bar_y, fw, bar_h),
                    radiusX: 2.0,
                    radiusY: 2.0,
                };
                let bar_col = if is_best {
                    GOLD
                } else if w >= 0.515 {
                    CYAN
                } else if w < 0.485 {
                    CORAL
                } else {
                    0x5e7d8a
                };
                let fill_bar_b = target.CreateSolidColorBrush(&color_a(bar_col, alpha), None)?;
                target.FillRoundedRectangle(&fill, &fill_bar_b);
            }
            // Crisp 50% baseline diamond marker centered on track
            let mid_x = rx + rw * win_bar_ratio(0.50);
            let tick = diamond_path(&self.factory, mid_x, bar_y + bar_h * 0.5, 2.5)?;
            let tick_b = target.CreateSolidColorBrush(&color_a(GOLD_BRIGHT, 0.90 * alpha), None)?;
            target.FillGeometry(&tick, &tick_b, None);

            // Row 4: Recessed dark bottom insight tray (y0 + 64.5..86.5 => 11.5px bottom margin matching 10px top)
            let tray_x = x0 + 10.0;
            let tray_y = y0 + 64.5;
            let tray_w = card_w - 20.0;
            let tray_h = 22.0;
            let tray = D2D1_ROUNDED_RECT {
                rect: rect_f(tray_x, tray_y, tray_w, tray_h),
                radiusX: 3.0,
                radiusY: 3.0,
            };
            let tray_bg = target.CreateSolidColorBrush(&color_a(0x050e13, 0.92 * alpha), None)?;
            let tray_bd = target.CreateSolidColorBrush(
                &color_a(if is_best { 0x3b3520 } else { 0x1b3039 }, 0.90 * alpha),
                None,
            )?;
            target.FillRoundedRectangle(&tray, &tray_bg);
            target.DrawRoundedRectangle(&tray, &tray_bd, 0.85, None);

            let (insight_txt, insight_col) = if is_best {
                match lead_delta {
                    Some(d) => (format!("胜率领先 +{:.1}% · 推荐锁定", d * 100.0), CYAN),
                    None => ("本组胜率最高 · 推荐锁定".into(), CYAN),
                }
            } else if is_close {
                ("势均力敌 · 按阵容选".into(), CYAN)
            } else if is_weak {
                ("偏弱势 · 慎选".into(), CORAL)
            } else {
                ("表现平稳 · 可按手感选".into(), MUTED)
            };
            let gem = diamond_path(&self.factory, tray_x + 9.0, tray_y + tray_h * 0.5, 2.3)?;
            let ins_b = target.CreateSolidColorBrush(&color_a(insight_col, alpha), None)?;
            target.FillGeometry(&gem, &ins_b, None);
            let iw: Vec<u16> = insight_txt.encode_utf16().collect();
            target.DrawText(
                &iw,
                &self.formats.insight_zh,
                &rect_f(tray_x + 16.0, tray_y, tray_w - 22.0, tray_h),
                &ins_b,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
        Ok(())
    }

    unsafe fn paint_ear(&self, target: &ID2D1RenderTarget) -> Result<()> {
        let path = chamfered_path(
            &self.factory,
            rect_f(1.0, 1.0, EAR_W_LOG - 2.0, EAR_H_LOG - 2.0),
            6.0,
        )?;
        if let Ok(bg_grad) = linear_gradient_v(
            target,
            1.0,
            EAR_H_LOG - 1.0,
            &[
                (0.0, 0x142830, 0.95),
                (0.55, 0x09171d, 0.95),
                (1.0, 0x050d11, 0.96),
            ],
        ) {
            target.FillGeometry(&path, &bg_grad, None);
        } else {
            let bg = target.CreateSolidColorBrush(&color_a(0x09171d, 0.95), None)?;
            target.FillGeometry(&path, &bg, None);
        }
        if let Ok(bd_grad) = linear_gradient_v(
            target,
            1.0,
            EAR_H_LOG - 1.0,
            &[
                (0.0, GOLD_BRIGHT, 0.92),
                (0.5, GOLD, 0.88),
                (1.0, GOLD_DEEP, 0.86),
            ],
        ) {
            target.DrawGeometry(&path, &bd_grad, 1.35, None);
        }
        let top_gem = diamond_path(&self.factory, EAR_W_LOG * 0.5, 16.0, 2.5)?;
        let gold_b = target.CreateSolidColorBrush(&color_a(GOLD_BRIGHT, 0.95), None)?;
        target.FillGeometry(&top_gem, &gold_b, None);
        let rail_x = if self.ear_side == DockSide::Left {
            EAR_W_LOG - 2.0
        } else {
            2.0
        };
        let rail_b = target.CreateSolidColorBrush(&color_a(GOLD_BRIGHT, 0.90), None)?;
        target.DrawLine(
            windows_numerics::Vector2 { X: rail_x, Y: 10.0 },
            windows_numerics::Vector2 {
                X: rail_x,
                Y: EAR_H_LOG - 10.0,
            },
            &rail_b,
            1.6,
            None,
        );
        let title_b = target.CreateSolidColorBrush(&color_a(GOLD_BRIGHT, 1.0), None)?;
        for (idx, ch) in ["符", "择"].into_iter().enumerate() {
            let w: Vec<u16> = ch.encode_utf16().collect();
            target.DrawText(
                &w,
                &self.formats.ear_zh,
                &rect_f(0.0, 30.0 + idx as f32 * 18.0, EAR_W_LOG, 18.0),
                &title_b,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
        let arrow = if self.ear_side == DockSide::Left {
            "‹"
        } else {
            "›"
        };
        let aw: Vec<u16> = arrow.encode_utf16().collect();
        let arrow_b = target.CreateSolidColorBrush(&color_a(CYAN, 1.0), None)?;
        target.DrawText(
            &aw,
            &self.formats.ear_arrow,
            &rect_f(0.0, 74.0, EAR_W_LOG, 22.0),
            &arrow_b,
            D2D1_DRAW_TEXT_OPTIONS_NONE,
            DWRITE_MEASURING_MODE_NATURAL,
        );
        Ok(())
    }

    unsafe fn draw_ear(&mut self, width: u32, height: u32) -> Result<()> {
        let recreate = self
            .ear_buf
            .as_ref()
            .is_none_or(|b| b.dib.width != width || b.dib.height != height);
        if recreate {
            self.ear_buf = Some(LayeredBuffer::new(&self.factory, width, height)?);
        }
        let buf = self.ear_buf.as_mut().unwrap();
        let sub = RECT {
            left: 0,
            top: 0,
            right: width as i32,
            bottom: height as i32,
        };
        buf.dc_target.BindDC(buf.dib.mem_dc, &sub)?;
        let target: ID2D1RenderTarget = buf.dc_target.cast()?;
        target.BeginDraw();
        target.SetTransform(&windows_numerics::Matrix3x2::identity());
        target.Clear(Some(&D2D1_COLOR_F {
            r: 0.,
            g: 0.,
            b: 0.,
            a: 0.,
        }));
        let sx = width as f32 / EAR_W_LOG;
        let sy = height as f32 / EAR_H_LOG;
        target.SetTransform(&windows_numerics::Matrix3x2 {
            M11: sx,
            M12: 0.,
            M21: 0.,
            M22: sy,
            M31: 0.,
            M32: 0.,
        });
        let draw_res = self.paint_ear(&target);
        let end_res = target.EndDraw(None, None);
        if draw_res.is_err() || end_res.is_err() {
            if end_res
                .as_ref()
                .err()
                .is_some_and(|e| e.code() == D2DERR_RECREATE_TARGET)
            {
                self.ear_buf = None;
            }
            return draw_res.and(end_res);
        }
        Ok(())
    }
}

unsafe fn present_hwnd(hwnd: HWND, mem_dc: HDC, width: i32, height: i32) {
    let size = SIZE {
        cx: width,
        cy: height,
    };
    let src = POINT { x: 0, y: 0 };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let _ = UpdateLayeredWindow(
        hwnd,
        None,
        None,
        Some(&size),
        Some(mem_dc),
        Some(&src),
        COLORREF(0),
        Some(&blend),
        ULW_ALPHA,
    );
}

unsafe fn sync_windows_ptr(ptr: *mut NativeState) {
    let (active, has_content, show_ear, canvas_hwnd, ear_hwnd) = {
        let s = &*ptr;
        (
            s.active,
            !s.snapshot.choices.is_empty()
                || s.snapshot
                    .bench_slots
                    .iter()
                    .any(|b| b.id > 0 && b.win.is_some())
                || s.snapshot.team_avg_win.is_some()
                || s.snapshot.comp_advice.is_some()
                || s.snapshot.allies.iter().any(Option::is_some),
            s.snapshot.show_ear_tab,
            s.canvas_hwnd,
            s.ear_hwnd,
        )
    };
    if !active {
        if IsWindowVisible(canvas_hwnd).as_bool() {
            let _ = ShowWindow(canvas_hwnd, SW_HIDE);
        }
        if IsWindowVisible(ear_hwnd).as_bool() {
            let _ = ShowWindow(ear_hwnd, SW_HIDE);
        }
        return;
    }
    let Some(vp) = active_client_viewport() else {
        if IsWindowVisible(canvas_hwnd).as_bool() {
            let _ = ShowWindow(canvas_hwnd, SW_HIDE);
        }
        if IsWindowVisible(ear_hwnd).as_bool() {
            let _ = ShowWindow(ear_hwnd, SW_HIDE);
        }
        return;
    };
    if !vp.foreground_ok {
        if IsWindowVisible(canvas_hwnd).as_bool() {
            let _ = ShowWindow(canvas_hwnd, SW_HIDE);
        }
        if IsWindowVisible(ear_hwnd).as_bool() {
            let _ = ShowWindow(ear_hwnd, SW_HIDE);
        }
        return;
    }
    let cw = (vp.rect.right - vp.rect.left).max(1);
    let ch = (vp.rect.bottom - vp.rect.top).max(1);
    let work = monitor_work_area_for(vp.rect);
    let dpi_scale = (GetDpiForWindow(canvas_hwnd) as f32 / 96.0).clamp(1.0, 2.5);
    let (want_w, min_w) = unified_dock_widths(dpi_scale);
    let dock = dock_rect_for_client(vp.rect, work, want_w, min_w);
    let scale = (cw as f32 / 1280.0).clamp(0.8, 2.0);
    let ew = (EAR_W_LOG * scale).round().max(24.0) as i32;
    let eh = (EAR_H_LOG * scale).round().max(84.0) as i32;
    let ex = match dock.side {
        DockSide::Left => (vp.rect.left - 4 - ew).max(work.left),
        DockSide::Right => (vp.rect.right + 4).min(work.right - ew),
    };
    let ey = vp.rect.top + (ch - eh) / 2;

    let (rect_changed, side_changed) = {
        let s = &mut *ptr;
        let rc = s.last_client != Some(vp.rect);
        let sc = s.ear_side != dock.side;
        s.last_client = Some(vp.rect);
        s.ear_side = dock.side;
        (rc, sc)
    };

    if has_content {
        if rect_changed || !IsWindowVisible(canvas_hwnd).as_bool() {
            let _ = SetWindowPos(
                canvas_hwnd,
                Some(HWND_TOPMOST),
                vp.rect.left,
                vp.rect.top,
                cw,
                ch,
                SWP_NOACTIVATE,
            );
            let present = {
                let s = &mut *ptr;
                if s.draw_canvas(cw as u32, ch as u32).is_ok() {
                    s.canvas_buf
                        .as_ref()
                        .map(|b| (b.dib.mem_dc, b.dib.width as i32, b.dib.height as i32))
                } else {
                    s.last_client = None;
                    None
                }
            };
            if let Some((dc, w, h)) = present {
                present_hwnd(canvas_hwnd, dc, w, h);
                if !IsWindowVisible(canvas_hwnd).as_bool() {
                    let _ = ShowWindow(canvas_hwnd, SW_SHOWNOACTIVATE);
                }
            }
        }
    } else if IsWindowVisible(canvas_hwnd).as_bool() {
        let _ = ShowWindow(canvas_hwnd, SW_HIDE);
    }

    if show_ear {
        if rect_changed || side_changed || !IsWindowVisible(ear_hwnd).as_bool() {
            let _ = SetWindowPos(ear_hwnd, Some(HWND_TOPMOST), ex, ey, ew, eh, SWP_NOACTIVATE);
            let present = {
                let s = &mut *ptr;
                if s.draw_ear(ew as u32, eh as u32).is_ok() {
                    s.ear_buf
                        .as_ref()
                        .map(|b| (b.dib.mem_dc, b.dib.width as i32, b.dib.height as i32))
                } else {
                    s.last_client = None;
                    None
                }
            };
            if let Some((dc, w, h)) = present {
                present_hwnd(ear_hwnd, dc, w, h);
                if !IsWindowVisible(ear_hwnd).as_bool() {
                    let _ = ShowWindow(ear_hwnd, SW_SHOWNOACTIVATE);
                }
            }
        }
    } else if IsWindowVisible(ear_hwnd).as_bool() {
        let _ = ShowWindow(ear_hwnd, SW_HIDE);
    }
}

unsafe fn repaint_canvas_ptr(ptr: *mut NativeState) {
    let (hwnd, rect) = {
        let s = &*ptr;
        (s.canvas_hwnd, s.last_client)
    };
    let Some(rect) = rect else { return };
    let cw = (rect.right - rect.left).max(1) as u32;
    let ch = (rect.bottom - rect.top).max(1) as u32;
    let present = {
        let s = &mut *ptr;
        if s.draw_canvas(cw, ch).is_ok() {
            s.canvas_buf
                .as_ref()
                .map(|b| (b.dib.mem_dc, b.dib.width as i32, b.dib.height as i32))
        } else {
            None
        }
    };
    if let Some((dc, w, h)) = present {
        present_hwnd(hwnd, dc, w, h);
    }
}

unsafe extern "system" fn canvas_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut NativeState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_TIMER if wp.0 == TRACK_TIMER => {
            sync_windows_ptr(ptr);
            LRESULT(0)
        }
        WM_TIMER if wp.0 == ANIM_TIMER => {
            let still = {
                let s = &mut *ptr;
                if s.has_active_anim() {
                    true
                } else {
                    s.anim_started = None;
                    false
                }
            };
            if !still {
                let _ = KillTimer(Some(hwnd), ANIM_TIMER);
            }
            repaint_canvas_ptr(ptr);
            LRESULT(0)
        }
        WM_NCDESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe extern "system" fn ear_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut NativeState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONUP => {
            (&*ptr).expand_requested.store(true, Ordering::Release);
            LRESULT(0)
        }
        WM_NCDESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

struct ThreadDpi(DPI_AWARENESS_CONTEXT);
impl Drop for ThreadDpi {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            unsafe {
                SetThreadDpiAwarenessContext(self.0);
            }
        }
    }
}

struct Com(bool);
impl Com {
    fn new() -> Result<Self> {
        unsafe {
            let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            if hr.is_ok() {
                Ok(Self(true))
            } else if hr == RPC_E_CHANGED_MODE {
                Ok(Self(false))
            } else {
                hr.ok()?;
                Ok(Self(false))
            }
        }
    }
}
impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

pub struct ChampCrownOverlay {
    // Field drop order is declaration order: drop Direct2D/DirectWrite state & HWNDs BEFORE COM.
    state: Box<NativeState>,
    expand_requested: Arc<AtomicBool>,
    _dpi: ThreadDpi,
    _com: Com,
}

impl ChampCrownOverlay {
    pub fn new() -> std::result::Result<Self, Box<dyn std::error::Error>> {
        let com = Com::new()?;
        let expand_requested = Arc::new(AtomicBool::new(false));
        unsafe {
            let dpi = ThreadDpi(SetThreadDpiAwarenessContext(
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            ));
            let mut state = Box::new(NativeState::new(expand_requested.clone())?);
            let instance = GetModuleHandleW(None)?;
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(canvas_proc),
                hInstance: instance.into(),
                lpszClassName: w!("FuzeChampCrownCanvas"),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                ..Default::default()
            });
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(ear_proc),
                hInstance: instance.into(),
                lpszClassName: w!("FuzeChampEarTab"),
                hCursor: LoadCursorW(None, IDC_HAND)?,
                ..Default::default()
            });
            let ptr: *mut NativeState = &mut *state;
            let canvas_hwnd = CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW
                    | WS_EX_TOPMOST,
                w!("FuzeChampCrownCanvas"),
                w!("符择 · 选人皇冠"),
                WS_POPUP,
                0,
                0,
                16,
                16,
                None,
                None,
                Some(instance.into()),
                Some(ptr.cast()),
            )?;
            let ear_hwnd = match CreateWindowExW(
                WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                w!("FuzeChampEarTab"),
                w!("符择 · 展开侧翼"),
                WS_POPUP,
                0,
                0,
                30,
                114,
                None,
                None,
                Some(instance.into()),
                Some(ptr.cast()),
            ) {
                Ok(h) => h,
                Err(e) => {
                    let _ = DestroyWindow(canvas_hwnd);
                    return Err(e.into());
                }
            };
            // Champ Select uses LCU data only (never screen capture), so keep the overlay
            // visible to user screenshots / OBS instead of setting WDA_EXCLUDEFROMCAPTURE.
            state.canvas_hwnd = canvas_hwnd;
            state.ear_hwnd = ear_hwnd;
            let _ = SetTimer(Some(canvas_hwnd), TRACK_TIMER, 80, None);
            Ok(Self {
                state,
                expand_requested,
                _dpi: dpi,
                _com: com,
            })
        }
    }

    pub fn take_expand_request(&self) -> bool {
        self.expand_requested.swap(false, Ordering::AcqRel)
    }

    pub fn update(
        &mut self,
        view: Option<&View>,
        wing_collapsed: bool,
        choices_override: Option<&[Hero]>,
        comp_advice: Option<(String, bool)>,
    ) {
        let Some(view) = view else {
            self.hide();
            return;
        };
        let local_hero: Option<&Hero> = view
            .local_slot
            .and_then(|i| view.team.get(i))
            .filter(|h| h.id > 0);
        let local_win = local_hero.and_then(|h| h.win);
        let choice_slice = choices_override.or_else(|| {
            if local_hero.is_none() {
                view.choices.as_deref()
            } else {
                None
            }
        });
        let choices = choice_slice
            .filter(|c| c.len() == 2 || c.len() == 3)
            .map(|c| {
                c.iter()
                    .map(|h| ChoiceItem {
                        id: h.id,
                        name: if h.title.is_empty() {
                            h.name.clone()
                        } else {
                            h.title.clone()
                        },
                        tier: hero_tier_letter(h.tier, h.win),
                        win: h.win,
                        pick: h.pick,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let bench_slots: Vec<BenchItem> = view
            .bench_slots
            .iter()
            .take(10)
            .map(|h| {
                if h.id == 0 {
                    BenchItem {
                        id: 0,
                        tier: "B",
                        win: None,
                        upgrade: false,
                    }
                } else {
                    BenchItem {
                        id: h.id,
                        tier: hero_tier_letter(h.tier, h.win),
                        win: h.win,
                        upgrade: match (h.win, local_win) {
                            (Some(bw), Some(lw)) => bw >= lw + 0.02,
                            (Some(bw), None) => bw >= 0.54,
                            _ => false,
                        },
                    }
                }
            })
            .collect();
        let allies: Vec<Option<AllyBadge>> = view
            .team
            .iter()
            .take(5)
            .enumerate()
            .map(|(slot, h)| {
                (h.id > 0).then_some(())?;
                let win = h.win?;
                Some(AllyBadge {
                    id: h.id,
                    tier: hero_tier_letter(h.tier, Some(win)),
                    win,
                    is_local: view.local_slot == Some(slot),
                })
            })
            .collect();
        let team_wins: Vec<f64> = view
            .team
            .iter()
            .filter(|h| h.id > 0)
            .filter_map(|h| h.win)
            .collect();
        let team_avg_win =
            (!team_wins.is_empty()).then(|| team_wins.iter().sum::<f64>() / team_wins.len() as f64);
        let next = CrownSnapshot {
            choices,
            bench_slots,
            allies,
            team_avg_win,
            comp_advice: comp_advice.filter(|(s, _)| !s.trim().is_empty()),
            show_ear_tab: wing_collapsed,
        };
        let choices_changed = next.choices != self.state.snapshot.choices;
        let changed = next != self.state.snapshot || !self.state.active;
        self.state.snapshot = next;
        self.state.active = true;
        unsafe {
            let ptr = self.state.as_mut() as *mut NativeState;
            if choices_changed
                && !self.state.snapshot.choices.is_empty()
                && client_animations_enabled()
            {
                self.state.anim_started = Some(Instant::now());
                let _ = SetTimer(Some(self.state.canvas_hwnd), ANIM_TIMER, 16, None);
            }
            if changed {
                self.state.last_client = None;
                sync_windows_ptr(ptr);
            }
        }
    }

    pub fn tick(&mut self) {
        if self.state.active {
            unsafe {
                sync_windows_ptr(self.state.as_mut() as *mut NativeState);
            }
        }
    }

    pub fn hide(&mut self) {
        if !self.state.active {
            return;
        }
        self.state.active = false;
        self.state.snapshot = CrownSnapshot::default();
        self.state.anim_started = None;
        self.state.last_client = None;
        unsafe {
            let _ = KillTimer(Some(self.state.canvas_hwnd), ANIM_TIMER);
            let _ = ShowWindow(self.state.canvas_hwnd, SW_HIDE);
            let _ = ShowWindow(self.state.ear_hwnd, SW_HIDE);
        }
    }
}

impl Drop for ChampCrownOverlay {
    fn drop(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.state.canvas_hwnd), ANIM_TIMER);
            let _ = KillTimer(Some(self.state.canvas_hwnd), TRACK_TIMER);
            if IsWindow(Some(self.state.ear_hwnd)).as_bool() {
                let _ = DestroyWindow(self.state.ear_hwnd);
            }
            if IsWindow(Some(self.state.canvas_hwnd)).as_bool() {
                let _ = DestroyWindow(self.state.canvas_hwnd);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dock_rect_picks_wider_side_on_2k_and_standard_layouts() {
        let work_2k = RECT {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1400,
        };
        // User's exact 2K screenshot layout: client sits right-of-center with 555px open on left.
        let right_client = RECT {
            left: 555,
            top: 100,
            right: 2470,
            bottom: 1177,
        };
        let (want_w, min_w) = unified_dock_widths(1.0);
        let left_dock = dock_rect_for_client(right_client, work_2k, want_w, min_w);
        assert_eq!(left_dock.side, DockSide::Left);
        assert!(left_dock.fits_outside);
        assert_eq!(left_dock.y, right_client.top);
        assert_eq!(left_dock.height, right_client.bottom - right_client.top);
        assert!(left_dock.x + left_dock.width < right_client.left);

        // Left-aligned client: dock smoothly switches to the Right edge.
        let left_client = RECT {
            left: 80,
            top: 100,
            right: 1680,
            bottom: 1000,
        };
        let right_dock = dock_rect_for_client(left_client, work_2k, want_w, min_w);
        assert_eq!(right_dock.side, DockSide::Right);
        assert!(right_dock.fits_outside);
        assert!(right_dock.x > left_client.right);
        assert_eq!(right_dock.height, 900);

        // Constrained 1920px monitor at 150% DPI with centered 1600px client: neither side fits
        // min_w = 510px without overlapping client => fits_outside must be false so wing stays collapsed!
        let work_1080 = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        let tight_client = RECT {
            left: 160,
            top: 70,
            right: 1760,
            bottom: 970,
        };
        let (want_150, min_150) = unified_dock_widths(1.5);
        let tight_dock = dock_rect_for_client(tight_client, work_1080, want_150, min_150);
        assert!(!tight_dock.fits_outside);

        // 1920px monitor at 125% DPI with left-aligned 1280px client: right side has 640px >= want_125
        let (want_125, min_125) = unified_dock_widths(1.25);
        let left_1280 = RECT {
            left: 20,
            top: 100,
            right: 1300,
            bottom: 820,
        };
        let dock_125 = dock_rect_for_client(left_1280, work_1080, want_125, min_125);
        assert!(dock_125.fits_outside);
        assert_eq!(dock_125.side, DockSide::Right);
        assert!(dock_125.x > left_1280.right);
    }

    #[test]
    fn bench_pills_align_without_overlapping_bench_grab_buttons() {
        for (cw, ch) in [
            (1024.0, 576.0),
            (1280.0, 720.0),
            (1600.0, 900.0),
            (1920.0, 1080.0),
            (2560.0, 1440.0),
        ] {
            let portrait_bottom = 60.0 / 720.0 * ch;
            let grab_top = 81.0 / 720.0 * ch;
            let mut prev_right = 0.0f32;
            for slot in 0..10 {
                let (x, y, w, h) = bench_pill_bounds(slot, cw, ch);
                assert!(
                    y >= portrait_bottom,
                    "slot {slot} covered top bench portrait at {cw}x{ch}: {y} < {portrait_bottom}"
                );
                assert!(
                    y + h <= grab_top + 0.5,
                    "slot {slot} overlapped grab strip at {cw}x{ch}: {} > {grab_top}",
                    y + h
                );
                if slot > 0 {
                    assert!(
                        x > prev_right,
                        "adjacent bench pills touched at slot {slot}"
                    );
                }
                prev_right = x + w;
            }
            // Left 5-ally badges never touch each other or overlap the top-left team header
            let (_, hy, _, hh) = team_header_bounds(true, cw, ch);
            let mut prev_ally_bottom = hy + hh;
            for slot in 0..5 {
                let (_, ay, _, ah) = ally_badge_bounds(slot, cw, ch);
                assert!(
                    ay > prev_ally_bottom,
                    "ally slot {slot} overlapped prior element"
                );
                prev_ally_bottom = ay + ah;
            }
        }
    }

    #[test]
    fn choice_centers_and_tiers_match_contract() {
        assert_eq!(choice_card_centers(2).len(), 2);
        assert_eq!(choice_card_centers(3).len(), 3);
        assert!(choice_card_centers(0).is_empty());
        assert_eq!(hero_tier_letter(Some(1), Some(0.45)), "S");
        assert_eq!(hero_tier_letter(None, Some(0.54)), "S");
        assert_eq!(hero_tier_letter(None, Some(0.52)), "A");
        assert_eq!(hero_tier_letter(None, Some(0.49)), "B");
        assert_eq!(hero_tier_letter(None, Some(0.46)), "C");
    }

    #[test]
    fn direct2d_overlay_renders_clean_non_overlapping_crowns_and_bench_pills() {
        let _com = Com::new().unwrap();
        unsafe {
            let mut state = NativeState::new(Arc::new(AtomicBool::new(false))).unwrap();
            state.snapshot = CrownSnapshot {
                choices: vec![
                    ChoiceItem {
                        id: 245,
                        name: "时间刺客".into(),
                        tier: "A",
                        win: Some(0.537),
                        pick: Some(0.084),
                    },
                    ChoiceItem {
                        id: 33,
                        name: "披甲龙龟".into(),
                        tier: "C",
                        win: Some(0.462),
                        pick: Some(0.031),
                    },
                ],
                bench_slots: vec![
                    BenchItem {
                        id: 58,
                        tier: "B",
                        win: Some(0.491),
                        upgrade: false,
                    },
                    BenchItem {
                        id: 240,
                        tier: "A",
                        win: Some(0.531),
                        upgrade: false,
                    },
                    BenchItem {
                        id: 266,
                        tier: "S",
                        win: Some(0.564),
                        upgrade: true,
                    },
                ],
                allies: vec![
                    Some(AllyBadge {
                        id: 17,
                        tier: "S",
                        win: 0.536,
                        is_local: false,
                    }),
                    None,
                    Some(AllyBadge {
                        id: 245,
                        tier: "A",
                        win: 0.537,
                        is_local: true,
                    }),
                    Some(AllyBadge {
                        id: 202,
                        tier: "A",
                        win: 0.528,
                        is_local: false,
                    }),
                    None,
                ],
                team_avg_win: Some(0.534),
                comp_advice: Some(("缺前排 · 偏物理".into(), true)),
                show_ear_tab: true,
            };
            state.draw_canvas(1280, 720).unwrap();
            let buf = state.canvas_buf.as_ref().unwrap();
            let px = std::slice::from_raw_parts(buf.dib.bits, 1280 * 720 * 4);
            let alpha_at = |x: usize, y: usize| px[(y * 1280 + x) * 4 + 3];
            // Top-left team average + comp header painted cleanly
            assert!(alpha_at(100, 58) > 200);
            // Left ally badges painted on slots 0, 2, 3 and absent on empty slot 1
            assert!(alpha_at(85, 163) > 200);
            assert_eq!(alpha_at(85, 242), 0);
            assert!(alpha_at(85, 321) > 200);
            assert!(alpha_at(85, 400) > 200);
            // Left and right Choice Crowns both painted
            assert!(alpha_at(530, 520) > 200);
            assert!(alpha_at(748, 520) > 200);
            // Clean transparent gap between left and right Choice Crowns (x = 639)
            assert_eq!(alpha_at(639, 520), 0);
            // Bench pills painted cleanly below portraits (y = 62..79) with 0-alpha gaps
            assert_eq!(alpha_at(378, 50), 0);
            assert!(alpha_at(378, 70) > 200);
            assert_eq!(alpha_at(407, 70), 0);
            assert!(alpha_at(437, 70) > 200);
            assert_eq!(alpha_at(466, 70), 0);
            assert!(alpha_at(495, 70) > 200);
            // Zero overlap with bench_strip `[抢]` buttons at y = 81..101
            assert_eq!(alpha_at(378, 86), 0);

            // Empty slot 0 (`[0, 22, 11]`) must leave slot 0 transparent and paint slots 1 & 2,
            // and comp-only header without `team_avg_win` must still render cleanly.
            state.snapshot.team_avg_win = None;
            state.snapshot.bench_slots = vec![
                BenchItem {
                    id: 0,
                    tier: "B",
                    win: None,
                    upgrade: false,
                },
                BenchItem {
                    id: 22,
                    tier: "A",
                    win: Some(0.531),
                    upgrade: false,
                },
                BenchItem {
                    id: 11,
                    tier: "S",
                    win: Some(0.564),
                    upgrade: true,
                },
            ];
            state.draw_canvas(1280, 720).unwrap();
            let px2 = std::slice::from_raw_parts(
                state.canvas_buf.as_ref().unwrap().dib.bits,
                1280 * 720 * 4,
            );
            let alpha2 = |x: usize, y: usize| px2[(y * 1280 + x) * 4 + 3];
            assert!(alpha2(100, 58) > 200); // comp-only header still painted!
            assert_eq!(alpha2(378, 70), 0); // slot 0 empty => transparent!
            assert!(alpha2(437, 70) > 200); // slot 1 (hero 22) painted!
            assert!(alpha2(495, 70) > 200); // slot 2 (hero 11) painted!

            if let Some(path) = std::env::var_os("FUZE_CHAMP_CROWN_PNG") {
                // Un-premultiply BGRA onto dark obsidian backdrop for crystal-clear visual audit
                let mut rgba = vec![0u8; 1280 * 720 * 4];
                for (src, dst) in px.chunks_exact(4).zip(rgba.chunks_exact_mut(4)) {
                    let a = src[3] as f32 / 255.0;
                    let inv = 1.0 - a;
                    dst[0] = (src[2] as f32 + 10.0 * inv).min(255.0) as u8;
                    dst[1] = (src[1] as f32 + 20.0 * inv).min(255.0) as u8;
                    dst[2] = (src[0] as f32 + 26.0 * inv).min(255.0) as u8;
                    dst[3] = 255;
                }
                image::RgbaImage::from_raw(1280, 720, rgba)
                    .unwrap()
                    .save(path)
                    .unwrap();
            }
        }
    }
}
