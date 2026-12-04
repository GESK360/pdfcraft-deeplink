#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod deeplink;
mod overlay;
mod pdfcraft_locate;
mod reader;
mod registry;
mod tray;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HWND};
use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};

use deeplink::{build_markdown_link, build_uri};
use pdfcraft_locate::{find_pdfcraft_exe, find_pdfcraft_main_windows, open_deep_link};
use reader::read_active_pdf;
use registry::{
    current_protocol_command, is_autostart_enabled, is_protocol_registered, load_config,
    register_protocol, set_autostart, to_wide_null, unregister_protocol,
};

fn show_error_box(title: &str, message: &str) {
    let title_w = to_wide_null(title);
    let msg_w = to_wide_null(message);
    unsafe {
        MessageBoxW(
            HWND::default(),
            PCWSTR(msg_w.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            MB_OK | MB_ICONERROR,
        );
    }
}

fn attach_parent_console_if_any() {
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let args: Vec<String> = std::env::args().skip(1).collect();

    if let Some(first) = args.first() {
        match first.as_str() {
            "--open" => {
                let Some(uri) = args.get(1) else {
                    show_error_box("PdfCraft Deep Link", "缺少要打开的 pdfcraft:// 链接参数。");
                    std::process::exit(1);
                };
                let mut cfg = load_config();
                if let Err(err) = open_deep_link(uri, &mut cfg) {
                    show_error_box("PdfCraft Deep Link 打开失败", &err);
                    std::process::exit(1);
                }
                return;
            }
            arg if arg.to_ascii_lowercase().starts_with("pdfcraft:") => {
                let mut cfg = load_config();
                if let Err(err) = open_deep_link(arg, &mut cfg) {
                    show_error_box("PdfCraft Deep Link 打开失败", &err);
                    std::process::exit(1);
                }
                return;
            }
            "--install" | "--install-autostart" => {
                attach_parent_console_if_any();
                let enable_autostart = first == "--install-autostart";
                match std::env::current_exe() {
                    Ok(exe) => {
                        if let Err(e) = register_protocol(&exe) {
                            eprintln!("注册协议失败: {e}");
                            std::process::exit(1);
                        }
                        println!("已注册 pdfcraft:// 协议 -> {}", exe.display());
                        if enable_autostart {
                            if let Err(e) = set_autostart(&exe, true) {
                                eprintln!("设置开机自启失败: {e}");
                                std::process::exit(1);
                            }
                            println!("已开启开机自启。");
                        }
                    }
                    Err(e) => {
                        eprintln!("获取当前程序路径失败: {e}");
                        std::process::exit(1);
                    }
                }
                return;
            }
            "--uninstall" => {
                attach_parent_console_if_any();
                if let Err(e) = unregister_protocol() {
                    eprintln!("注销协议失败: {e}");
                    std::process::exit(1);
                }
                if let Ok(exe) = std::env::current_exe() {
                    let _ = set_autostart(&exe, false);
                }
                println!("已移除 pdfcraft:// 协议与开机自启设置。");
                return;
            }
            "--test-read" => {
                attach_parent_console_if_any();
                match read_active_pdf(None) {
                    Ok(info) => {
                        let uri = build_uri(&info.path, info.page);
                        let md = build_markdown_link(&info.path, info.page);
                        println!("file_name   : {}", info.file_name);
                        println!("full_path   : {}", info.path.display());
                        println!("page        : {}", info.page);
                        println!(
                            "total_pages : {}",
                            info.total_pages
                                .map(|n| n.to_string())
                                .unwrap_or_else(|| "unknown".into())
                        );
                        println!("deep_link   : {uri}");
                        println!("markdown    : {md}");
                    }
                    Err(e) => {
                        eprintln!("读取失败: {e}");
                        std::process::exit(1);
                    }
                }
                return;
            }
            "--status" => {
                attach_parent_console_if_any();
                let mut cfg = load_config();
                let exe = std::env::current_exe().ok();
                let pdfcraft = find_pdfcraft_exe(&mut cfg);
                let windows = find_pdfcraft_main_windows();
                println!(
                    "plugin_exe  : {}",
                    exe.as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "unknown".into())
                );
                println!(
                    "pdfcraft    : {}",
                    pdfcraft
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "not found".into())
                );
                println!("open_windows: {}", windows.len());
                println!(
                    "protocol_ok : {}",
                    exe.as_ref()
                        .map(|e| is_protocol_registered(e))
                        .unwrap_or(false)
                );
                println!(
                    "protocol_cmd: {}",
                    current_protocol_command().unwrap_or_else(|| "not registered".into())
                );
                println!("autostart   : {}", is_autostart_enabled());
                println!("right_bar   : {}", cfg.right_click_bar);
                return;
            }
            "-h" | "--help" => {
                attach_parent_console_if_any();
                println!("pdfcraft-deeplink.exe");
                println!("  (无参数)             启动系统托盘守护进程（右键悬浮条 + Ctrl+Shift+L）");
                println!("  --open <uri>         打开 pdfcraft:// 链接并跳转到对应页");
                println!("  --install            注册当前用户级 pdfcraft:// 协议");
                println!("  --install-autostart  注册协议并开启开机自启");
                println!("  --uninstall          卸载协议与开机自启");
                println!("  --test-read          读取当前 PdfCraft 打开的文档与页码");
                println!("  --status             查看检测到的 PdfCraft 路径与注册状态");
                return;
            }
            other => {
                attach_parent_console_if_any();
                eprintln!("未知参数: {other}");
                std::process::exit(2);
            }
        }
    }

    // Daemon mode: ensure single instance
    let mutex_name = to_wide_null(r"Local\PdfCraftDeepLinkDaemon_v1");
    let mutex_handle = unsafe { CreateMutexW(None, false, PCWSTR(mutex_name.as_ptr())) };
    if let Ok(handle) = mutex_handle {
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            unsafe {
                let _ = CloseHandle(handle);
            }
            return;
        }
        // Keep handle alive for process lifetime; self-heal protocol registration
        if let Ok(exe) = std::env::current_exe() {
            if !is_protocol_registered(&exe) {
                let _ = register_protocol(&exe);
            }
        }
        if let Err(e) = tray::run_daemon() {
            show_error_box("PdfCraft Deep Link 运行错误", &e);
        }
        unsafe {
            let _ = CloseHandle(handle);
        }
    }
}
