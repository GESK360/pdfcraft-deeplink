use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HWND, LPARAM, MAX_PATH};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE,
    KEY_ENUMERATE_SUB_KEYS, KEY_QUERY_VALUE,
};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, BringWindowToTop, EnumWindows, GetAncestor, GetWindowTextLengthW,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, SetForegroundWindow,
    ShowWindow, GA_ROOT, SW_RESTORE, SW_SHOW,
};

use crate::deeplink::{format_pdfcraft_arg, parse_uri};
use crate::registry::{read_reg_sz, save_config, to_wide_null, AppConfig};

static PID_CACHE: OnceLock<Mutex<HashMap<u32, (bool, Instant)>>> = OnceLock::new();

fn pid_cache() -> &'static Mutex<HashMap<u32, (bool, Instant)>> {
    PID_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn query_process_exe(pid: u32) -> Option<PathBuf> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if ok && len > 0 {
            Some(PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
        } else {
            None
        }
    }
}

pub fn is_pdfcraft_pid(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let now = Instant::now();
    if let Ok(cache) = pid_cache().lock() {
        if let Some(&(is_pc, ts)) = cache.get(&pid) {
            if now.duration_since(ts) < Duration::from_secs(5) {
                return is_pc;
            }
        }
    }
    let is_pc = query_process_exe(pid)
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().eq_ignore_ascii_case("pdfcraft.exe")))
        .unwrap_or(false);
    if let Ok(mut cache) = pid_cache().lock() {
        if cache.len() > 256 {
            cache.clear();
        }
        cache.insert(pid, (is_pc, now));
    }
    is_pc
}

pub fn is_pdfcraft_hwnd(hwnd: HWND) -> Option<(HWND, u32)> {
    if hwnd.0.is_null() {
        return None;
    }
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    let target = if root.0.is_null() { hwnd } else { root };
    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(target, Some(&mut pid));
    }
    if is_pdfcraft_pid(pid) {
        Some((target, pid))
    } else {
        None
    }
}

pub fn get_window_title(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let copied = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..copied as usize])
    }
}

pub fn find_pdfcraft_pids() -> Vec<(u32, PathBuf)> {
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return out;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let name_len = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let exe_name = String::from_utf16_lossy(&entry.szExeFile[..name_len]);
                if exe_name.eq_ignore_ascii_case("pdfcraft.exe") {
                    if let Some(p) = query_process_exe(entry.th32ProcessID) {
                        out.push((entry.th32ProcessID, p));
                    }
                }
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    out
}

pub fn find_pdfcraft_main_windows() -> Vec<(HWND, u32, String)> {
    let pids: Vec<u32> = find_pdfcraft_pids().into_iter().map(|(pid, _)| pid).collect();
    if pids.is_empty() {
        return Vec::new();
    }
    struct Ctx<'a> {
        pids: &'a [u32],
        found: Vec<(HWND, u32, String)>,
    }
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> windows::Win32::Foundation::BOOL {
        let ctx = &mut *(lparam.0 as *mut Ctx<'_>);
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if ctx.pids.contains(&pid) && IsWindowVisible(hwnd).as_bool() {
            let title = get_window_title(hwnd);
            if !title.is_empty() && title != "Winit Thread Event Target" {
                ctx.found.push((hwnd, pid, title));
            }
        }
        true.into()
    }
    let mut ctx = Ctx {
        pids: &pids,
        found: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM((&mut ctx as *mut Ctx<'_>) as isize));
    }
    ctx.found
}

fn find_exe_from_uninstall_key(root: HKEY, subkey: &str) -> Option<PathBuf> {
    let subkey_w = to_wide_null(subkey);
    let mut hkey = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            root,
            PCWSTR(subkey_w.as_ptr()),
            0,
            KEY_ENUMERATE_SUB_KEYS | KEY_QUERY_VALUE,
            &mut hkey,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let mut idx: u32 = 0;
    let mut name_buf = [0u16; MAX_PATH as usize];
    let result = loop {
        let mut name_len = name_buf.len() as u32;
        let status = unsafe {
            RegEnumKeyExW(
                hkey,
                idx,
                PWSTR(name_buf.as_mut_ptr()),
                &mut name_len,
                None,
                PWSTR::null(),
                None,
                None,
            )
        };
        if status != ERROR_SUCCESS {
            break None;
        }
        idx += 1;
        let child = String::from_utf16_lossy(&name_buf[..name_len as usize]);
        let full = format!("{subkey}\\{child}");
        if let Some(display_name) = read_reg_sz(root, &full, Some("DisplayName")) {
            if display_name.eq_ignore_ascii_case("PdfCraft") {
                if let Some(loc) = read_reg_sz(root, &full, Some("InstallLocation")) {
                    let cand = Path::new(loc.trim().trim_matches('"')).join("pdfcraft.exe");
                    if cand.is_file() {
                        break Some(cand);
                    }
                }
                if let Some(icon) = read_reg_sz(root, &full, Some("DisplayIcon")) {
                    let clean = icon.split(',').next().unwrap_or("").trim().trim_matches('"');
                    let cand = PathBuf::from(clean);
                    if cand.is_file() && cand.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("pdfcraft.exe")) {
                        break Some(cand);
                    }
                }
            }
        }
    };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    result
}

fn extract_exe_from_command(cmd: &str) -> Option<PathBuf> {
    let trimmed = cmd.trim();
    if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        let p = PathBuf::from(&rest[..end]);
        return p.is_file().then_some(p);
    }
    let first = trimmed.split_whitespace().next()?;
    let p = PathBuf::from(first);
    p.is_file().then_some(p)
}

fn cache_detected_exe(config: &mut AppConfig, path: &Path) {
    let s = path.to_string_lossy().into_owned();
    if config.last_known_pdfcraft_exe.as_deref() != Some(s.as_str()) {
        config.last_known_pdfcraft_exe = Some(s);
        let _ = save_config(config);
    }
}

pub fn find_pdfcraft_exe(config: &mut AppConfig) -> Option<PathBuf> {
    if let Some(ov) = config.pdfcraft_exe_override.as_deref() {
        let p = PathBuf::from(ov.trim().trim_matches('"'));
        if p.is_file() {
            return Some(p);
        }
    }

    // 1. Running pdfcraft.exe
    if let Some((_, p)) = find_pdfcraft_pids().into_iter().next() {
        if p.is_file() {
            cache_detected_exe(config, &p);
            return Some(p);
        }
    }

    // 2. Previously cached pdfcraft.exe path
    if let Some(cached) = config.last_known_pdfcraft_exe.as_deref() {
        let p = PathBuf::from(cached.trim().trim_matches('"'));
        if p.is_file() {
            return Some(p);
        }
    }

    // 3. Registry Uninstall / App Paths / Applications
    for (root, key) in [
        (HKEY_CURRENT_USER, r"Software\Microsoft\Windows\CurrentVersion\Uninstall"),
        (HKEY_LOCAL_MACHINE, r"Software\Microsoft\Windows\CurrentVersion\Uninstall"),
        (HKEY_LOCAL_MACHINE, r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall"),
    ] {
        if let Some(p) = find_exe_from_uninstall_key(root, key) {
            cache_detected_exe(config, &p);
            return Some(p);
        }
    }
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        if let Some(p) = read_reg_sz(root, r"Software\Microsoft\Windows\CurrentVersion\App Paths\pdfcraft.exe", None) {
            let cand = PathBuf::from(p.trim().trim_matches('"'));
            if cand.is_file() {
                cache_detected_exe(config, &cand);
                return Some(cand);
            }
        }
        if let Some(cmd) = read_reg_sz(
            root,
            r"Software\Classes\Applications\pdfcraft.exe\shell\open\command",
            None,
        ) {
            if let Some(cand) = extract_exe_from_command(&cmd) {
                cache_detected_exe(config, &cand);
                return Some(cand);
            }
        }
    }

    // 4. Well-known install locations
    let mut candidates: Vec<PathBuf> = vec![
        PathBuf::from(r"C:\Program Files\ArtCraft\PdfCraft\pdfcraft.exe"),
        PathBuf::from(r"C:\Program Files\PdfCraft\pdfcraft.exe"),
        PathBuf::from(r"C:\Program Files (x86)\PdfCraft\pdfcraft.exe"),
    ];
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let l = PathBuf::from(local);
        candidates.push(l.join("Programs").join("PdfCraft").join("pdfcraft.exe"));
        candidates.push(l.join("ArtCraft").join("PdfCraft").join("pdfcraft.exe"));
    }
    if let Some(pf) = std::env::var_os("ProgramFiles") {
        let p = PathBuf::from(pf);
        candidates.push(p.join("ArtCraft").join("PdfCraft").join("pdfcraft.exe"));
        candidates.push(p.join("PdfCraft").join("pdfcraft.exe"));
    }
    for cand in candidates {
        if cand.is_file() {
            cache_detected_exe(config, &cand);
            return Some(cand);
        }
    }

    // 5. PATH lookup
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let cand = dir.join("pdfcraft.exe");
            if cand.is_file() {
                cache_detected_exe(config, &cand);
                return Some(cand);
            }
        }
    }

    None
}

pub fn bring_pdfcraft_to_foreground() -> bool {
    let windows = find_pdfcraft_main_windows();
    let Some((hwnd, pid, _)) = windows.into_iter().next() else {
        return false;
    };
    unsafe {
        let _ = AllowSetForegroundWindow(pid);
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        if SetForegroundWindow(hwnd).as_bool() {
            return true;
        }
        // Fallback: briefly attach thread input to current foreground window's thread
        let fg = windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
        let fg_tid = if !fg.0.is_null() {
            GetWindowThreadProcessId(fg, None)
        } else {
            0
        };
        let cur_tid = GetCurrentThreadId();
        let target_tid = GetWindowThreadProcessId(hwnd, None);
        if fg_tid != 0 && fg_tid != cur_tid {
            let _ = AttachThreadInput(cur_tid, fg_tid, true);
        }
        if target_tid != 0 && target_tid != cur_tid {
            let _ = AttachThreadInput(cur_tid, target_tid, true);
        }
        let _ = BringWindowToTop(hwnd);
        let ok = SetForegroundWindow(hwnd).as_bool();
        if target_tid != 0 && target_tid != cur_tid {
            let _ = AttachThreadInput(cur_tid, target_tid, false);
        }
        if fg_tid != 0 && fg_tid != cur_tid {
            let _ = AttachThreadInput(cur_tid, fg_tid, false);
        }
        ok
    }
}

pub fn open_deep_link(uri: &str, config: &mut AppConfig) -> Result<(), String> {
    let target = parse_uri(uri)?;
    if !target.path.is_file() {
        return Err(format!("找不到目标 PDF 文件:\n{}", target.path.display()));
    }
    let exe = find_pdfcraft_exe(config)
        .ok_or_else(|| "未找到 PdfCraft 主程序 (pdfcraft.exe)。请先启动一次 PdfCraft，或在配置中指定路径。".to_string())?;

    let was_running = !find_pdfcraft_main_windows().is_empty();
    let arg = format_pdfcraft_arg(&target);

    Command::new(&exe)
        .arg(&arg)
        .spawn()
        .map_err(|e| format!("启动 PdfCraft 失败: {e}"))?;

    if was_running {
        std::thread::sleep(Duration::from_millis(160));
        let _ = bring_pdfcraft_to_foreground();
    } else {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if !find_pdfcraft_main_windows().is_empty() {
                std::thread::sleep(Duration::from_millis(120));
                let _ = bring_pdfcraft_to_foreground();
                break;
            }
            std::thread::sleep(Duration::from_millis(80));
        }
    }

    Ok(())
}
