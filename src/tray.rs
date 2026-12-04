use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU64, Ordering};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject, HBITMAP};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CallNextHookEx, CreateIconIndirect, CreatePopupMenu, CreateWindowExW,
    DefWindowProcW, DestroyIcon, DestroyMenu, DispatchMessageW, GetAncestor, GetCursorPos,
    GetForegroundWindow, GetMessageW, GetWindowRect, PostMessageW, PostQuitMessage,
    RegisterClassExW, SetForegroundWindow, SetWindowsHookExW, TrackPopupMenu, TranslateMessage,
    UnhookWindowsHookEx, WindowFromPoint, EVENT_SYSTEM_FOREGROUND, GA_ROOT, HICON, HHOOK, HMENU,
    HWND_MESSAGE, ICONINFO, MF_CHECKED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG,
    MSLLHOOKSTRUCT, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RIGHTBUTTON, WH_MOUSE_LL,
    WINEVENT_OUTOFCONTEXT, WM_APP, WM_COMMAND, WM_DESTROY, WM_HOTKEY, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_MOUSEWHEEL, WM_NULL, WM_RBUTTONDOWN, WM_RBUTTONUP,
    WNDCLASSEXW,
};

use crate::deeplink::{build_markdown_link, build_uri};
use crate::overlay::{copy_text_to_clipboard, PillWindow, ToastWindow};
use crate::pdfcraft_locate::{find_pdfcraft_main_windows, is_pdfcraft_hwnd};
use crate::reader::{read_active_pdf, ActivePdfInfo};
use crate::registry::{
    is_autostart_enabled, load_config, register_protocol, save_config, set_autostart, to_wide_null,
    AppConfig,
};

const WM_APP_TRAY: u32 = WM_APP + 1;
const WM_APP_RIGHT_CLICK: u32 = WM_APP + 2;
const WM_APP_PILL_READY: u32 = WM_APP + 3;
const WM_APP_HIDE_PILL: u32 = WM_APP + 4;
const WM_APP_TOAST: u32 = WM_APP + 5;

const HOTKEY_COPY_URI: i32 = 1;

const MENU_COPY_URI: usize = 101;
const MENU_COPY_MD: usize = 102;
const MENU_TOGGLE_BAR: usize = 103;
const MENU_TOGGLE_AUTOSTART: usize = 104;
const MENU_REREGISTER: usize = 105;
const MENU_EXIT: usize = 106;

static MSG_HWND: AtomicIsize = AtomicIsize::new(0);
static RIGHT_CLICK_BAR_ENABLED: AtomicBool = AtomicBool::new(true);
static PILL_VISIBLE: AtomicBool = AtomicBool::new(false);
static PILL_LEFT: AtomicI32 = AtomicI32::new(0);
static PILL_TOP: AtomicI32 = AtomicI32::new(0);
static PILL_RIGHT: AtomicI32 = AtomicI32::new(0);
static PILL_BOTTOM: AtomicI32 = AtomicI32::new(0);

static RDOWN_HWND: AtomicIsize = AtomicIsize::new(0);
static RDOWN_X: AtomicI32 = AtomicI32::new(0);
static RDOWN_Y: AtomicI32 = AtomicI32::new(0);

static CLICK_GENERATION: AtomicU64 = AtomicU64::new(0);
static HOTKEY_ACTIVE: AtomicBool = AtomicBool::new(false);

struct DaemonState {
    config: AppConfig,
    pill: PillWindow,
    toast: ToastWindow,
    tray_icon: HICON,
    mouse_hook: HHOOK,
    fg_hook: HWINEVENTHOOK,
}

thread_local! {
    static DAEMON: RefCell<Option<DaemonState>> = const { RefCell::new(None) };
    static PENDING_PILL: RefCell<Option<(u64, POINT, ActivePdfInfo)>> = const { RefCell::new(None) };
    static PENDING_TOAST: RefCell<Option<(POINT, String)>> = const { RefCell::new(None) };
}

fn sync_pill_bounds(pill: &PillWindow) {
    let vis = pill.is_visible();
    PILL_VISIBLE.store(vis, Ordering::Relaxed);
    if vis {
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(pill.hwnd(), &mut rect).is_ok() } {
            PILL_LEFT.store(rect.left, Ordering::Relaxed);
            PILL_TOP.store(rect.top, Ordering::Relaxed);
            PILL_RIGHT.store(rect.right, Ordering::Relaxed);
            PILL_BOTTOM.store(rect.bottom, Ordering::Relaxed);
        }
    }
}

fn hide_pill_and_sync(pill: &PillWindow) {
    pill.hide();
    PILL_VISIBLE.store(false, Ordering::Relaxed);
}

fn update_hotkey_for_foreground(msg_hwnd: HWND, fg_hwnd: HWND) {
    if is_pdfcraft_hwnd(fg_hwnd).is_some() {
        if !HOTKEY_ACTIVE.swap(true, Ordering::SeqCst) {
            let mods: HOT_KEY_MODIFIERS = MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT;
            let ok = unsafe { RegisterHotKey(msg_hwnd, HOTKEY_COPY_URI, mods, b'L' as u32).is_ok() };
            if !ok {
                HOTKEY_ACTIVE.store(false, Ordering::SeqCst);
            }
        }
    } else {
        if HOTKEY_ACTIVE.swap(false, Ordering::SeqCst) {
            unsafe {
                let _ = UnregisterHotKey(msg_hwnd, HOTKEY_COPY_URI);
            }
        }
        // Dismiss floating bar if PdfCraft loses foreground (unless click is on our own pill)
        if PILL_VISIBLE.load(Ordering::Relaxed) {
            let mut pt = POINT::default();
            let _ = unsafe { GetCursorPos(&mut pt) };
            let inside = pt.x >= PILL_LEFT.load(Ordering::Relaxed)
                && pt.x <= PILL_RIGHT.load(Ordering::Relaxed)
                && pt.y >= PILL_TOP.load(Ordering::Relaxed)
                && pt.y <= PILL_BOTTOM.load(Ordering::Relaxed);
            if !inside {
                unsafe {
                    let _ = PostMessageW(msg_hwnd, WM_APP_HIDE_PILL, WPARAM(0), LPARAM(0));
                }
            }
        }
    }
}

unsafe extern "system" fn fg_event_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _id_event_thread: u32,
    _dwms_event_time: u32,
) {
    let msg_hwnd = HWND(MSG_HWND.load(Ordering::Relaxed) as *mut core::ffi::c_void);
    if !msg_hwnd.0.is_null() {
        update_hotkey_for_foreground(msg_hwnd, hwnd);
    }
}

unsafe extern "system" fn low_level_mouse_proc(
    n_code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if n_code >= 0 {
        let msg = wparam.0 as u32;
        if msg == WM_LBUTTONDOWN || msg == WM_MBUTTONDOWN || msg == WM_MOUSEWHEEL {
            if PILL_VISIBLE.load(Ordering::Relaxed) {
                let info = &*(lparam.0 as *const MSLLHOOKSTRUCT);
                let pt = info.pt;
                let inside = pt.x >= PILL_LEFT.load(Ordering::Relaxed)
                    && pt.x <= PILL_RIGHT.load(Ordering::Relaxed)
                    && pt.y >= PILL_TOP.load(Ordering::Relaxed)
                    && pt.y <= PILL_BOTTOM.load(Ordering::Relaxed);
                if !inside {
                    let msg_hwnd =
                        HWND(MSG_HWND.load(Ordering::Relaxed) as *mut core::ffi::c_void);
                    if !msg_hwnd.0.is_null() {
                        let _ = PostMessageW(msg_hwnd, WM_APP_HIDE_PILL, WPARAM(0), LPARAM(0));
                    }
                }
            }
        } else if msg == WM_RBUTTONDOWN && RIGHT_CLICK_BAR_ENABLED.load(Ordering::Relaxed) {
            let info = &*(lparam.0 as *const MSLLHOOKSTRUCT);
            let pt = info.pt;
            let hit = WindowFromPoint(pt);
            if let Some((root, _)) = is_pdfcraft_hwnd(hit) {
                RDOWN_HWND.store(root.0 as isize, Ordering::Relaxed);
                RDOWN_X.store(pt.x, Ordering::Relaxed);
                RDOWN_Y.store(pt.y, Ordering::Relaxed);
            } else {
                RDOWN_HWND.store(0, Ordering::Relaxed);
            }
        } else if msg == WM_RBUTTONUP && RIGHT_CLICK_BAR_ENABLED.load(Ordering::Relaxed) {
            let prev_hwnd = RDOWN_HWND.swap(0, Ordering::Relaxed);
            if prev_hwnd != 0 {
                let info = &*(lparam.0 as *const MSLLHOOKSTRUCT);
                let pt = info.pt;
                let dx = (pt.x - RDOWN_X.load(Ordering::Relaxed)).abs();
                let dy = (pt.y - RDOWN_Y.load(Ordering::Relaxed)).abs();
                if dx <= 8 && dy <= 8 {
                    let hit = WindowFromPoint(pt);
                    let root = GetAncestor(hit, GA_ROOT);
                    let root_val = if root.0.is_null() { hit } else { root };
                    if root_val.0 as isize == prev_hwnd {
                        let mut rect = RECT::default();
                        let allow = if GetWindowRect(root_val, &mut rect).is_ok() {
                            // Skip top window caption area; allow tabs and document area
                            pt.y - rect.top > 36
                        } else {
                            true
                        };
                        if allow {
                            let msg_hwnd =
                                HWND(MSG_HWND.load(Ordering::Relaxed) as *mut core::ffi::c_void);
                            if !msg_hwnd.0.is_null() {
                                let packed = ((pt.x as i16 as u16) as usize)
                                    | (((pt.y as i16 as u16) as usize) << 16);
                                let _ = PostMessageW(
                                    msg_hwnd,
                                    WM_APP_RIGHT_CLICK,
                                    WPARAM(packed),
                                    LPARAM(prev_hwnd),
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    CallNextHookEx(HHOOK::default(), n_code, wparam, lparam)
}

/// Create a 32x32 RGBA rounded badge icon in memory so no external `.ico` file is required.
fn create_tray_icon() -> Option<HICON> {
    const W: i32 = 32;
    const H: i32 = 32;
    let mut pixels = vec![0u8; (W * H * 4) as usize];

    for y in 0..H {
        for x in 0..W {
            let idx = ((y * W + x) * 4) as usize;
            // Rounded square SDF
            let fx = x as f32 - 15.5;
            let fy = y as f32 - 15.5;
            let ax = fx.abs() - 10.0;
            let ay = fy.abs() - 10.0;
            let outside = (ax.max(0.0).powi(2) + ay.max(0.0).powi(2)).sqrt() + ax.max(ay).min(0.0) - 4.5;
            if outside <= 0.0 {
                // Indigo-blue gradient background (BGRA)
                let t = (x + y) as f32 / 62.0;
                let r = (37.0 + t * 42.0) as u8;
                let g = (99.0 - t * 20.0) as u8;
                let b = (235.0 - t * 10.0) as u8;
                pixels[idx] = b;
                pixels[idx + 1] = g;
                pixels[idx + 2] = r;
                pixels[idx + 3] = 255;

                // Draw crisp white link/page glyph in center
                let in_outer_ring = ((fx - 2.0).powi(2) + (fy + 2.0).powi(2)).sqrt();
                let in_inner_ring = ((fx + 2.0).powi(2) + (fy - 2.0).powi(2)).sqrt();
                let is_link = (in_outer_ring >= 3.2 && in_outer_ring <= 5.6 && fx >= -1.0 && fy <= 3.0)
                    || (in_inner_ring >= 3.2 && in_inner_ring <= 5.6 && fx <= 1.0 && fy >= -3.0)
                    || ((fx + fy).abs() <= 1.5 && fx.abs() <= 4.5 && fy.abs() <= 4.5);
                if is_link {
                    pixels[idx] = 255;
                    pixels[idx + 1] = 255;
                    pixels[idx + 2] = 255;
                    pixels[idx + 3] = 255;
                }
            }
        }
    }

    unsafe {
        let color_bmp: HBITMAP = CreateBitmap(W, H, 1, 32, Some(pixels.as_ptr().cast()));
        if color_bmp.is_invalid() {
            return None;
        }
        let mask_bytes = vec![0u8; ((W * H) / 8) as usize];
        let mask_bmp: HBITMAP = CreateBitmap(W, H, 1, 1, Some(mask_bytes.as_ptr().cast()));
        let info = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp,
            hbmColor: color_bmp,
        };
        let icon = CreateIconIndirect(&info).ok();
        let _ = DeleteObject(color_bmp);
        if !mask_bmp.is_invalid() {
            let _ = DeleteObject(mask_bmp);
        }
        icon
    }
}

fn add_tray_icon(hwnd: HWND, icon: HICON) {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: WM_APP_TRAY,
        hIcon: icon,
        ..Default::default()
    };
    let tip = "PdfCraft Deep Link 插件 (Ctrl+Shift+L 复制当前页)";
    for (dst, src) in nid.szTip.iter_mut().zip(tip.encode_utf16()) {
        *dst = src;
    }
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

fn remove_tray_icon(hwnd: HWND) {
    let nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        ..Default::default()
    };
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

fn spawn_copy_current_page(msg_hwnd: HWND, markdown: bool, pt: POINT) {
    let msg_isize = msg_hwnd.0 as isize;
    std::thread::spawn(move || {
        let msg_h = HWND(msg_isize as *mut core::ffi::c_void);
        let msg = match read_active_pdf(None) {
            Ok(info) => {
                let text = if markdown {
                    build_markdown_link(&info.path, info.page)
                } else {
                    build_uri(&info.path, info.page)
                };
                match copy_text_to_clipboard(&text) {
                    Ok(()) => {
                        if markdown {
                            format!("✓ 已复制第 {} 页 Markdown 链接", info.page)
                        } else {
                            format!("✓ 已复制第 {} 页链接", info.page)
                        }
                    }
                    Err(e) => format!("复制失败: {e}"),
                }
            }
            Err(e) => e,
        };
        PENDING_TOAST.with(|_| {});
        let boxed = Box::new((pt, msg));
        unsafe {
            let _ = PostMessageW(
                msg_h,
                WM_APP_TOAST,
                WPARAM(0),
                LPARAM(Box::into_raw(boxed) as isize),
            );
        }
    });
}

fn anchor_point_for_pdfcraft() -> POINT {
    if let Some((hwnd, _, _)) = find_pdfcraft_main_windows().into_iter().next() {
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut rect).is_ok() } {
            return POINT {
                x: (rect.left + rect.right) / 2,
                y: rect.bottom - 52,
            };
        }
    }
    let mut pt = POINT::default();
    let _ = unsafe { GetCursorPos(&mut pt) };
    pt
}

fn show_tray_menu(hwnd: HWND, right_click_bar: bool) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let add_item = |id: usize, text: &str, checked: Option<bool>| {
            let wide = to_wide_null(text);
            let mut flags = MF_STRING;
            if let Some(c) = checked {
                flags |= if c { MF_CHECKED } else { MF_UNCHECKED };
            }
            let _ = AppendMenuW(menu, flags, id, PCWSTR(wide.as_ptr()));
        };

        add_item(MENU_COPY_URI, "复制当前页链接 (Ctrl+Shift+L)", None);
        add_item(MENU_COPY_MD, "复制 Markdown 链接", None);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        add_item(MENU_TOGGLE_BAR, "右键弹出悬浮复制条", Some(right_click_bar));
        add_item(MENU_TOGGLE_AUTOSTART, "开机自动启动", Some(is_autostart_enabled()));
        add_item(MENU_REREGISTER, "重新注册 pdfcraft:// 协议", None);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        add_item(MENU_EXIT, "退出", None);

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let _ = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            0,
            hwnd,
            None,
        );
        let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
    }
}

unsafe extern "system" fn daemon_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_APP_TRAY => {
            let ev = lparam.0 as u32;
            if ev == WM_RBUTTONUP {
                let enabled = DAEMON.with(|d| {
                    d.borrow()
                        .as_ref()
                        .map(|s| s.config.right_click_bar)
                        .unwrap_or(true)
                });
                show_tray_menu(hwnd, enabled);
            } else if ev == WM_LBUTTONDBLCLK {
                let pt = anchor_point_for_pdfcraft();
                spawn_copy_current_page(hwnd, false, pt);
            }
            LRESULT(0)
        }
        WM_HOTKEY => {
            if wparam.0 as i32 == HOTKEY_COPY_URI {
                let pt = anchor_point_for_pdfcraft();
                spawn_copy_current_page(hwnd, false, pt);
            }
            LRESULT(0)
        }
        WM_APP_HIDE_PILL => {
            DAEMON.with(|d| {
                if let Some(st) = d.borrow().as_ref() {
                    hide_pill_and_sync(&st.pill);
                }
            });
            LRESULT(0)
        }
        WM_APP_RIGHT_CLICK => {
            DAEMON.with(|d| {
                if let Some(st) = d.borrow().as_ref() {
                    hide_pill_and_sync(&st.pill);
                }
            });
            let x = (wparam.0 & 0xFFFF) as u16 as i16 as i32;
            let y = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            let pt = POINT { x, y };
            let target_hwnd = HWND(lparam.0 as *mut core::ffi::c_void);
            let gen = CLICK_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
            let target_isize = target_hwnd.0 as isize;
            let msg_isize = hwnd.0 as isize;

            std::thread::spawn(move || {
                let target = HWND(target_isize as *mut core::ffi::c_void);
                let msg_h = HWND(msg_isize as *mut core::ffi::c_void);
                if let Ok(info) = read_active_pdf(Some(target)) {
                    if CLICK_GENERATION.load(Ordering::SeqCst) == gen {
                        let payload = Box::new((gen, pt, info));
                        let _ = PostMessageW(
                            msg_h,
                            WM_APP_PILL_READY,
                            WPARAM(0),
                            LPARAM(Box::into_raw(payload) as isize),
                        );
                    }
                }
            });
            LRESULT(0)
        }
        WM_APP_PILL_READY => {
            let ptr = lparam.0 as *mut (u64, POINT, ActivePdfInfo);
            if !ptr.is_null() {
                let (gen, pt, info) = *Box::from_raw(ptr);
                if CLICK_GENERATION.load(Ordering::SeqCst) == gen {
                    DAEMON.with(|d| {
                        if let Some(st) = d.borrow().as_ref() {
                            st.pill.show_for(pt, info);
                            sync_pill_bounds(&st.pill);
                        }
                    });
                }
            }
            LRESULT(0)
        }
        WM_APP_TOAST => {
            let ptr = lparam.0 as *mut (POINT, String);
            if !ptr.is_null() {
                let (pt, text) = *Box::from_raw(ptr);
                DAEMON.with(|d| {
                    if let Some(st) = d.borrow().as_ref() {
                        st.toast.show(pt, &text);
                    }
                });
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let cmd = wparam.0 & 0xFFFF;
            match cmd {
                MENU_COPY_URI => {
                    let pt = anchor_point_for_pdfcraft();
                    spawn_copy_current_page(hwnd, false, pt);
                }
                MENU_COPY_MD => {
                    let pt = anchor_point_for_pdfcraft();
                    spawn_copy_current_page(hwnd, true, pt);
                }
                MENU_TOGGLE_BAR => {
                    DAEMON.with(|d| {
                        if let Some(st) = d.borrow_mut().as_mut() {
                            st.config.right_click_bar = !st.config.right_click_bar;
                            RIGHT_CLICK_BAR_ENABLED
                                .store(st.config.right_click_bar, Ordering::Relaxed);
                            if !st.config.right_click_bar {
                                hide_pill_and_sync(&st.pill);
                            }
                            let _ = save_config(&st.config);
                        }
                    });
                }
                MENU_TOGGLE_AUTOSTART => {
                    if let Ok(exe) = std::env::current_exe() {
                        let next = !is_autostart_enabled();
                        let _ = set_autostart(&exe, next);
                    }
                }
                MENU_REREGISTER => {
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    let msg_txt = match std::env::current_exe()
                        .map_err(|e| e.to_string())
                        .and_then(|exe| register_protocol(&exe))
                    {
                        Ok(()) => "✓ 已重新注册 pdfcraft:// 协议".to_string(),
                        Err(e) => format!("注册失败: {e}"),
                    };
                    DAEMON.with(|d| {
                        if let Some(st) = d.borrow().as_ref() {
                            st.toast.show(pt, &msg_txt);
                        }
                    });
                }
                MENU_EXIT => {
                    let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            remove_tray_icon(hwnd);
            if HOTKEY_ACTIVE.swap(false, Ordering::SeqCst) {
                let _ = UnregisterHotKey(hwnd, HOTKEY_COPY_URI);
            }
            DAEMON.with(|d| {
                if let Some(st) = d.borrow_mut().take() {
                    if !st.mouse_hook.is_invalid() {
                        let _ = UnhookWindowsHookEx(st.mouse_hook);
                    }
                    if !st.fg_hook.is_invalid() {
                        let _ = UnhookWinEvent(st.fg_hook);
                    }
                    if !st.tray_icon.is_invalid() {
                        let _ = DestroyIcon(st.tray_icon);
                    }
                }
            });
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

pub fn run_daemon() -> Result<(), String> {
    let mut config = load_config();
    let _ = crate::pdfcraft_locate::find_pdfcraft_exe(&mut config);
    RIGHT_CLICK_BAR_ENABLED.store(config.right_click_bar, Ordering::Relaxed);

    let class_name = to_wide_null("PdfCraftDeepLinkDaemon");
    let hinst = unsafe { GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))? };
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(daemon_wnd_proc),
        hInstance: hinst.into(),
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    unsafe {
        RegisterClassExW(&wc);
    }

    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(class_name.as_ptr()),
            PCWSTR::null(),
            Default::default(),
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            HMENU::default(),
            hinst,
            None,
        )
        .map_err(|e| format!("创建消息窗口失败: {e}"))?
    };
    MSG_HWND.store(hwnd.0 as isize, Ordering::SeqCst);

    let toast = ToastWindow::create()?;
    let pill = PillWindow::create(toast.hwnd())?;
    let tray_icon = create_tray_icon().unwrap_or_default();
    add_tray_icon(hwnd, tray_icon);

    let mouse_hook = unsafe {
        SetWindowsHookExW(WH_MOUSE_LL, Some(low_level_mouse_proc), hinst, 0)
            .map_err(|e| format!("安装鼠标钩子失败: {e}"))?
    };
    let fg_hook = unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(fg_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        )
    };

    DAEMON.with(|d| {
        *d.borrow_mut() = Some(DaemonState {
            config,
            pill,
            toast,
            tray_icon,
            mouse_hook,
            fg_hook,
        });
    });

    // Check current foreground window on startup
    unsafe {
        let fg = GetForegroundWindow();
        update_hotkey_for_foreground(hwnd, fg);
    }

    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    Ok(())
}
