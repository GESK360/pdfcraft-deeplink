use std::ffi::c_void;
use std::sync::Once;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint,
    FillRect, GetMonitorInfoW, GetTextExtentPoint32W, InvalidateRect, MonitorFromPoint,
    Rectangle, ReleaseDC, SelectObject, SetBkMode, SetTextColor, CLEARTYPE_QUALITY,
    CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DT_CENTER, DT_SINGLELINE, DT_VCENTER,
    FF_SWISS, FW_MEDIUM, FW_SEMIBOLD, GetDC, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, TRANSPARENT,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetCursorPos, GetWindowRect, KillTimer, RegisterClassExW,
    SetLayeredWindowAttributes, SetTimer, SetWindowPos, ShowWindow, CS_DROPSHADOW, CS_HREDRAW,
    CS_VREDRAW, HMENU, HWND_TOPMOST, IDC_HAND, LoadCursorW, LWA_ALPHA, MA_NOACTIVATE,
    SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE, WM_CREATE, WM_DESTROY,
    WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NCDESTROY, WM_PAINT, WM_TIMER,
    WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::deeplink::{build_markdown_link, build_uri};
use crate::reader::ActivePdfInfo;
use crate::registry::{is_windows_light_theme, to_wide_null};

const CF_UNICODETEXT_ID: u32 = 13;
const WM_MOUSELEAVE: u32 = 0x02A3;
const PILL_TIMER_ID: usize = 1001;
const TOAST_TIMER_ID: usize = 1002;
const PILL_TIMEOUT_MS: u32 = 8000;
const TOAST_TIMEOUT_MS: u32 = 1800;

pub fn copy_text_to_clipboard(text: &str) -> Result<(), String> {
    let wide = to_wide_null(text);
    let byte_len = wide.len() * std::mem::size_of::<u16>();
    unsafe {
        if OpenClipboard(HWND::default()).is_err() {
            // Brief retry in case another app just released the clipboard
            std::thread::sleep(std::time::Duration::from_millis(30));
            OpenClipboard(HWND::default()).map_err(|e| format!("打开剪贴板失败: {e}"))?;
        }
        let result = (|| {
            EmptyClipboard().map_err(|e| format!("清空剪贴板失败: {e}"))?;
            let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len)
                .map_err(|e| format!("分配剪贴板内存失败: {e}"))?;
            let ptr = GlobalLock(hmem);
            if ptr.is_null() {
                return Err("锁定剪贴板内存失败".to_string());
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr.cast::<u16>(), wide.len());
            let _ = GlobalUnlock(hmem);
            SetClipboardData(
                CF_UNICODETEXT_ID,
                windows::Win32::Foundation::HANDLE(hmem.0),
            )
            .map_err(|e| format!("写入剪贴板失败: {e}"))?;
            Ok(())
        })();
        let _ = CloseClipboard();
        result
    }
}

fn color_rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

fn scale_px(px: i32, dpi: u32) -> i32 {
    ((px as i64 * dpi as i64) + 48) as i32 / 96
}

fn make_ui_font(dpi: u32, pt_px: i32, bold: bool) -> windows::Win32::Graphics::Gdi::HFONT {
    let height = -scale_px(pt_px, dpi);
    let face = to_wide_null("Microsoft YaHei UI");
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            if bold { FW_SEMIBOLD.0 as i32 } else { FW_MEDIUM.0 as i32 },
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            CLEARTYPE_QUALITY.0 as u32,
            (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
            PCWSTR(face.as_ptr()),
        )
    }
}

fn apply_rounded_corners(hwnd: HWND) {
    let pref = DWMWCP_ROUND;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&pref as *const _) as *const c_void,
            std::mem::size_of_val(&pref) as u32,
        );
    }
}

fn monitor_work_area(pt: POINT) -> RECT {
    unsafe {
        let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut info).as_bool() {
            info.rcWork
        } else {
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            }
        }
    }
}

pub struct PillWindow {
    hwnd: HWND,
}

struct PillState {
    info: Option<ActivePdfInfo>,
    left_label: String,
    right_label: String,
    left_rect: RECT,
    right_rect: RECT,
    hover: u8,
    tracking_leave: bool,
    toast_hwnd: HWND,
    light_theme: bool,
}

impl PillWindow {
    pub fn create(toast_hwnd: HWND) -> Result<Self, String> {
        static REGISTER_ONCE: Once = Once::new();
        let class_name = to_wide_null("PdfCraftDeepLinkPill");
        let hinst = unsafe { GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))? };

        REGISTER_ONCE.call_once(|| {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW | CS_DROPSHADOW,
                lpfnWndProc: Some(pill_wnd_proc),
                hInstance: hinst.into(),
                hCursor: unsafe { LoadCursorW(None, IDC_HAND).unwrap_or_default() },
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            unsafe {
                RegisterClassExW(&wc);
            }
        });

        let state = Box::new(PillState {
            info: None,
            left_label: String::new(),
            right_label: "MD".to_string(),
            left_rect: RECT::default(),
            right_rect: RECT::default(),
            hover: 0,
            tracking_leave: false,
            toast_hwnd,
            light_theme: true,
        });

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED,
                PCWSTR(class_name.as_ptr()),
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                200,
                34,
                None,
                HMENU::default(),
                hinst,
                Some(Box::into_raw(state).cast()),
            )
            .map_err(|e| format!("创建悬浮复制条失败: {e}"))?
        };
        unsafe {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 248, LWA_ALPHA);
        }
        apply_rounded_corners(hwnd);
        Ok(Self { hwnd })
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn is_visible(&self) -> bool {
        unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(self.hwnd).as_bool() }
    }

    #[allow(dead_code)]
    pub fn contains_point(&self, pt: POINT) -> bool {
        if !self.is_visible() {
            return false;
        }
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(self.hwnd, &mut rect).is_ok() } {
            pt.x >= rect.left && pt.x <= rect.right && pt.y >= rect.top && pt.y <= rect.bottom
        } else {
            false
        }
    }

    pub fn hide(&self) {
        unsafe {
            let _ = KillTimer(self.hwnd, PILL_TIMER_ID);
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    pub fn show_for(&self, pt: POINT, info: ActivePdfInfo) {
        unsafe {
            let ptr = windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                self.hwnd,
                windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
            ) as *mut PillState;
            if ptr.is_null() {
                return;
            }
            let st = &mut *ptr;
            st.left_label = format!("复制第 {} 页链接", info.page);
            st.right_label = "MD".to_string();
            st.info = Some(info);
            st.hover = 0;
            st.tracking_leave = false;
            st.light_theme = is_windows_light_theme();

            let dpi = GetDpiForWindow(self.hwnd).max(96);
            let hdc = GetDC(self.hwnd);
            let font = make_ui_font(dpi, 13, false);
            let old_font = SelectObject(hdc, font);

            let mut left_sz = SIZE::default();
            let left_w = to_wide_null(&st.left_label);
            let _ = GetTextExtentPoint32W(hdc, &left_w[..left_w.len() - 1], &mut left_sz);

            let mut right_sz = SIZE::default();
            let right_w = to_wide_null(&st.right_label);
            let _ = GetTextExtentPoint32W(hdc, &right_w[..right_w.len() - 1], &mut right_sz);

            SelectObject(hdc, old_font);
            let _ = DeleteObject(font);
            ReleaseDC(self.hwnd, hdc);

            let pad_x = scale_px(12, dpi);
            let h = scale_px(32, dpi);
            let left_w_px = left_sz.cx + pad_x * 2;
            let right_w_px = right_sz.cx + scale_px(10, dpi) * 2;
            let total_w = left_w_px + 1 + right_w_px;

            st.left_rect = RECT {
                left: 0,
                top: 0,
                right: left_w_px,
                bottom: h,
            };
            st.right_rect = RECT {
                left: left_w_px + 1,
                top: 0,
                right: total_w,
                bottom: h,
            };

            let work = monitor_work_area(pt);
            let mut x = pt.x - scale_px(14, dpi);
            // Position ABOVE the cursor so PdfCraft's native right-click menu (down-right) stays completely unobstructed
            let mut y = pt.y - h - scale_px(12, dpi);
            if y < work.top + 6 {
                y = pt.y + scale_px(14, dpi);
            }
            if x + total_w > work.right - 6 {
                x = work.right - total_w - 6;
            }
            if x < work.left + 6 {
                x = work.left + 6;
            }

            let _ = SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                x,
                y,
                total_w,
                h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            let _ = InvalidateRect(self.hwnd, None, false);
            let _ = SetTimer(self.hwnd, PILL_TIMER_ID, PILL_TIMEOUT_MS, None);
        }
    }
}

unsafe extern "system" fn pill_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CREATE => {
            let cs = &*(lparam.0 as *const windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW);
            windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
                hwnd,
                windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                cs.lpCreateParams as isize,
            );
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE => {
            let ptr = windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                hwnd,
                windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
            ) as *mut PillState;
            if !ptr.is_null() {
                let st = &mut *ptr;
                if !st.tracking_leave {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                    st.tracking_leave = true;
                }
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let next_hover = if x < st.right_rect.left { 1 } else { 2 };
                if st.hover != next_hover {
                    st.hover = next_hover;
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            let ptr = windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                hwnd,
                windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
            ) as *mut PillState;
            if !ptr.is_null() {
                let st = &mut *ptr;
                st.tracking_leave = false;
                if st.hover != 0 {
                    st.hover = 0;
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let ptr = windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                hwnd,
                windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
            ) as *mut PillState;
            if !ptr.is_null() {
                let st = &mut *ptr;
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let is_md = x >= st.right_rect.left;
                let info_opt = st.info.clone();
                let toast_hwnd = st.toast_hwnd;
                let _ = KillTimer(hwnd, PILL_TIMER_ID);
                let _ = ShowWindow(hwnd, SW_HIDE);

                if let Some(info) = info_opt {
                    let text = if is_md {
                        build_markdown_link(&info.path, info.page)
                    } else {
                        build_uri(&info.path, info.page)
                    };
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    match copy_text_to_clipboard(&text) {
                        Ok(()) => {
                            let msg_txt = if is_md {
                                format!("✓ 已复制第 {} 页 Markdown 链接", info.page)
                            } else {
                                format!("✓ 已复制第 {} 页链接", info.page)
                            };
                            show_toast_hwnd(toast_hwnd, pt, &msg_txt);
                        }
                        Err(e) => {
                            show_toast_hwnd(toast_hwnd, pt, &format!("复制失败: {e}"));
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == PILL_TIMER_ID {
                let _ = KillTimer(hwnd, PILL_TIMER_ID);
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let ptr = windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                hwnd,
                windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
            ) as *const PillState;
            if !ptr.is_null() {
                let st = &*ptr;
                let mut rc = RECT::default();
                let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rc);
                let (bg, hover_bg, border, fg, muted_fg) = if st.light_theme {
                    (
                        color_rgb(252, 252, 253),
                        color_rgb(235, 242, 255),
                        color_rgb(208, 213, 221),
                        color_rgb(24, 24, 27),
                        color_rgb(37, 99, 235),
                    )
                } else {
                    (
                        color_rgb(38, 40, 46),
                        color_rgb(56, 68, 92),
                        color_rgb(68, 72, 82),
                        color_rgb(244, 244, 245),
                        color_rgb(96, 165, 250),
                    )
                };

                let bg_brush = CreateSolidBrush(bg);
                let pen = CreatePen(PS_SOLID, 1, border);
                let old_brush = SelectObject(hdc, bg_brush);
                let old_pen = SelectObject(hdc, pen);
                let _ = Rectangle(hdc, rc.left, rc.top, rc.right, rc.bottom);

                if st.hover == 1 {
                    let hb = CreateSolidBrush(hover_bg);
                    let r = RECT {
                        left: st.left_rect.left + 1,
                        top: st.left_rect.top + 1,
                        right: st.left_rect.right,
                        bottom: st.left_rect.bottom - 1,
                    };
                    FillRect(hdc, &r, hb);
                    let _ = DeleteObject(hb);
                } else if st.hover == 2 {
                    let hb = CreateSolidBrush(hover_bg);
                    let r = RECT {
                        left: st.right_rect.left,
                        top: st.right_rect.top + 1,
                        right: st.right_rect.right - 1,
                        bottom: st.right_rect.bottom - 1,
                    };
                    FillRect(hdc, &r, hb);
                    let _ = DeleteObject(hb);
                }

                // Divider line
                let div_brush = CreateSolidBrush(border);
                let div_rect = RECT {
                    left: st.left_rect.right,
                    top: 6,
                    right: st.left_rect.right + 1,
                    bottom: rc.bottom - 6,
                };
                FillRect(hdc, &div_rect, div_brush);
                let _ = DeleteObject(div_brush);

                let dpi = GetDpiForWindow(hwnd).max(96);
                let font = make_ui_font(dpi, 13, false);
                let bold_font = make_ui_font(dpi, 12, true);
                let old_font = SelectObject(hdc, font);
                SetBkMode(hdc, TRANSPARENT);

                SetTextColor(hdc, fg);
                let mut left_w = to_wide_null(&st.left_label);
                let left_len = left_w.len() - 1;
                let mut lrect = st.left_rect;
                DrawTextW(
                    hdc,
                    &mut left_w[..left_len],
                    &mut lrect,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );

                SelectObject(hdc, bold_font);
                SetTextColor(hdc, muted_fg);
                let mut right_w = to_wide_null(&st.right_label);
                let right_len = right_w.len() - 1;
                let mut rrect = st.right_rect;
                DrawTextW(
                    hdc,
                    &mut right_w[..right_len],
                    &mut rrect,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );

                SelectObject(hdc, old_font);
                let _ = DeleteObject(font);
                let _ = DeleteObject(bold_font);
                SelectObject(hdc, old_pen);
                SelectObject(hdc, old_brush);
                let _ = DeleteObject(pen);
                let _ = DeleteObject(bg_brush);
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_DESTROY => LRESULT(0),
        WM_NCDESTROY => {
            let ptr = windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
                hwnd,
                windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                0,
            ) as *mut PillState;
            if !ptr.is_null() {
                drop(Box::from_raw(ptr));
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

pub struct ToastWindow {
    hwnd: HWND,
}

struct ToastState {
    message: String,
    light_theme: bool,
}

impl ToastWindow {
    pub fn create() -> Result<Self, String> {
        static REGISTER_ONCE: Once = Once::new();
        let class_name = to_wide_null("PdfCraftDeepLinkToast");
        let hinst = unsafe { GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))? };

        REGISTER_ONCE.call_once(|| {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW | CS_DROPSHADOW,
                lpfnWndProc: Some(toast_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            unsafe {
                RegisterClassExW(&wc);
            }
        });

        let state = Box::new(ToastState {
            message: String::new(),
            light_theme: true,
        });

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_TRANSPARENT | WS_EX_LAYERED,
                PCWSTR(class_name.as_ptr()),
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                200,
                32,
                None,
                HMENU::default(),
                hinst,
                Some(Box::into_raw(state).cast()),
            )
            .map_err(|e| format!("创建提示窗失败: {e}"))?
        };
        unsafe {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 240, LWA_ALPHA);
        }
        apply_rounded_corners(hwnd);
        Ok(Self { hwnd })
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn show(&self, pt: POINT, message: &str) {
        show_toast_hwnd(self.hwnd, pt, message);
    }
}

pub fn show_toast_hwnd(hwnd: HWND, pt: POINT, message: &str) {
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        let ptr = windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
        ) as *mut ToastState;
        if ptr.is_null() {
            return;
        }
        let st = &mut *ptr;
        st.message = message.to_string();
        st.light_theme = is_windows_light_theme();

        let dpi = GetDpiForWindow(hwnd).max(96);
        let hdc = GetDC(hwnd);
        let font = make_ui_font(dpi, 13, false);
        let old_font = SelectObject(hdc, font);
        let mut sz = SIZE::default();
        let wide = to_wide_null(&st.message);
        let _ = GetTextExtentPoint32W(hdc, &wide[..wide.len() - 1], &mut sz);
        SelectObject(hdc, old_font);
        let _ = DeleteObject(font);
        ReleaseDC(hwnd, hdc);

        let w = sz.cx + scale_px(26, dpi);
        let h = scale_px(32, dpi);
        let work = monitor_work_area(pt);
        let mut x = pt.x - w / 2;
        let mut y = pt.y - h - scale_px(16, dpi);
        if y < work.top + 8 {
            y = pt.y + scale_px(20, dpi);
        }
        if x + w > work.right - 8 {
            x = work.right - w - 8;
        }
        if x < work.left + 8 {
            x = work.left + 8;
        }

        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            x,
            y,
            w,
            h,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = InvalidateRect(hwnd, None, false);
        let _ = SetTimer(hwnd, TOAST_TIMER_ID, TOAST_TIMEOUT_MS, None);
    }
}

unsafe extern "system" fn toast_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CREATE => {
            let cs = &*(lparam.0 as *const windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW);
            windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
                hwnd,
                windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                cs.lpCreateParams as isize,
            );
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_TIMER => {
            if wparam.0 == TOAST_TIMER_ID {
                let _ = KillTimer(hwnd, TOAST_TIMER_ID);
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let ptr = windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                hwnd,
                windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
            ) as *const ToastState;
            if !ptr.is_null() {
                let st = &*ptr;
                let mut rc = RECT::default();
                let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rc);
                let (bg, border, fg) = if st.light_theme {
                    (
                        color_rgb(24, 24, 27),
                        color_rgb(63, 63, 70),
                        color_rgb(250, 250, 250),
                    )
                } else {
                    (
                        color_rgb(30, 41, 59),
                        color_rgb(71, 85, 105),
                        color_rgb(248, 250, 252),
                    )
                };
                let brush = CreateSolidBrush(bg);
                let pen = CreatePen(PS_SOLID, 1, border);
                let old_brush = SelectObject(hdc, brush);
                let old_pen = SelectObject(hdc, pen);
                let _ = Rectangle(hdc, rc.left, rc.top, rc.right, rc.bottom);

                let dpi = GetDpiForWindow(hwnd).max(96);
                let font = make_ui_font(dpi, 13, false);
                let old_font = SelectObject(hdc, font);
                SetBkMode(hdc, TRANSPARENT);
                SetTextColor(hdc, fg);
                let mut wide = to_wide_null(&st.message);
                let wide_len = wide.len() - 1;
                DrawTextW(
                    hdc,
                    &mut wide[..wide_len],
                    &mut rc,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );
                SelectObject(hdc, old_font);
                let _ = DeleteObject(font);
                SelectObject(hdc, old_pen);
                SelectObject(hdc, old_brush);
                let _ = DeleteObject(pen);
                let _ = DeleteObject(brush);
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_NCDESTROY => {
            let ptr = windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
                hwnd,
                windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                0,
            ) as *mut ToastState;
            if !ptr.is_null() {
                drop(Box::from_raw(ptr));
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
