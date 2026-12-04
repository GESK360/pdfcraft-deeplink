use serde::Deserialize;
use std::path::{Path, PathBuf};
use windows::core::{Interface, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, MAX_PATH, RPC_E_CHANGED_MODE};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER,
    COINIT_MULTITHREADED, STGM_READ,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationSelectionItemPattern,
    IUIAutomationValuePattern, TreeScope_Descendants, UIA_ButtonControlTypeId,
    UIA_EditControlTypeId, UIA_SelectionItemPatternId, UIA_TabItemControlTypeId,
    UIA_TextControlTypeId, UIA_ValuePatternId,
};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink, SLGP_RAWPATH};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

use crate::pdfcraft_locate::{
    find_pdfcraft_main_windows, get_window_title, is_pdfcraft_hwnd, query_process_exe,
};
use crate::registry::to_wide_null;

#[derive(Debug, Clone)]
pub struct ActivePdfInfo {
    pub path: PathBuf,
    pub file_name: String,
    pub page: usize,
    pub total_pages: Option<usize>,
}

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init() -> Result<Self, String> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            Ok(Self { should_uninit: true })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self { should_uninit: false })
        } else {
            Err(format!("COM 初始化失败: {:?}", hr))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe { CoUninitialize() };
        }
    }
}

#[derive(Debug, Clone)]
struct UiaNodeInfo {
    control_type: i32,
    name: String,
    value: Option<String>,
    is_selected: Option<bool>,
}

fn read_uia_nodes(hwnd: HWND) -> Result<Vec<UiaNodeInfo>, String> {
    let _com = ComGuard::init()?;
    unsafe {
        let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("创建 UIAutomation 实例失败: {e}"))?;
        let root = uia
            .ElementFromHandle(hwnd)
            .map_err(|e| format!("获取窗口 UIA 节点失败: {e}"))?;
        let true_cond = uia
            .CreateTrueCondition()
            .map_err(|e| format!("创建 UIA 条件失败: {e}"))?;
        let arr = root
            .FindAll(TreeScope_Descendants, &true_cond)
            .map_err(|e| format!("遍历 UIA 树失败: {e}"))?;
        let len = arr.Length().unwrap_or(0);
        let mut nodes = Vec::with_capacity(len.max(0) as usize);
        for i in 0..len {
            let Ok(elem) = arr.GetElement(i) else {
                continue;
            };
            let control_type = elem.CurrentControlType().map(|c| c.0).unwrap_or(0);
            let name = elem.CurrentName().map(|b| b.to_string()).unwrap_or_default();
            let value = if control_type == UIA_EditControlTypeId.0 {
                read_value_pattern(&elem)
            } else {
                None
            };
            let is_selected = if control_type == UIA_TabItemControlTypeId.0 {
                read_selection_pattern(&elem)
            } else {
                None
            };
            nodes.push(UiaNodeInfo {
                control_type,
                name,
                value,
                is_selected,
            });
        }
        Ok(nodes)
    }
}

unsafe fn read_value_pattern(elem: &IUIAutomationElement) -> Option<String> {
    let pat = elem.GetCurrentPattern(UIA_ValuePatternId).ok()?;
    let vp: IUIAutomationValuePattern = pat.cast().ok()?;
    vp.CurrentValue().ok().map(|b| b.to_string())
}

unsafe fn read_selection_pattern(elem: &IUIAutomationElement) -> Option<bool> {
    let pat = elem.GetCurrentPattern(UIA_SelectionItemPatternId).ok()?;
    let sp: IUIAutomationSelectionItemPattern = pat.cast().ok()?;
    sp.CurrentIsSelected().ok().map(|b| b.as_bool())
}

fn is_mode_tab_name(name: &str) -> bool {
    matches!(
        name.trim(),
        "所有工具"
            | "编辑"
            | "转换"
            | "电子签名"
            | "All tools"
            | "Edit"
            | "Convert"
            | "E-Sign"
            | "Sign"
    )
}

fn extract_tab_name_and_page(nodes: &[UiaNodeInfo], window_title: &str) -> Result<(String, usize, Option<usize>), String> {
    // 1. Active document tab
    let mut tab_name = nodes
        .iter()
        .find(|n| {
            n.control_type == UIA_TabItemControlTypeId.0
                && n.is_selected == Some(true)
                && n.name.to_ascii_lowercase().ends_with(".pdf")
        })
        .map(|n| n.name.trim().to_string())
        .or_else(|| {
            nodes
                .iter()
                .find(|n| {
                    n.control_type == UIA_TabItemControlTypeId.0
                        && n.is_selected == Some(true)
                        && !n.name.trim().is_empty()
                        && !is_mode_tab_name(&n.name)
                })
                .map(|n| n.name.trim().to_string())
        });

    if tab_name.is_none() {
        let cleaned = clean_window_title(window_title);
        if !cleaned.is_empty()
            && !cleaned.eq_ignore_ascii_case("PdfCraft")
            && !cleaned.eq_ignore_ascii_case("PdfCraft Nightly")
        {
            tab_name = Some(cleaned);
        }
    }

    let file_name = tab_name.ok_or_else(|| "当前未打开 PDF 文档（可能处于主页）".to_string())?;

    // 2. Current page & total pages
    let mut page_info: Option<(usize, Option<usize>)> = None;
    for (idx, n) in nodes.iter().enumerate() {
        if n.control_type == UIA_EditControlTypeId.0 {
            let name_lower = n.name.trim().to_ascii_lowercase();
            if name_lower == "current page" || n.name.trim() == "当前页" {
                if let Some(p) = n.value.as_deref().and_then(|v| v.trim().parse::<usize>().ok()).filter(|&p| p >= 1) {
                    let total = nodes
                        .get(idx + 1)
                        .filter(|next| next.control_type == UIA_TextControlTypeId.0)
                        .and_then(|next| next.name.trim().parse::<usize>().ok())
                        .filter(|&t| t >= p);
                    page_info = Some((p, total));
                    break;
                }
            }
        }
    }

    // Fallback (localization-proof): Edit whose value >= 1 followed by Text >= page, near Buttons
    if page_info.is_none() {
        for (idx, n) in nodes.iter().enumerate() {
            if n.control_type == UIA_EditControlTypeId.0 {
                if let Some(p) = n.value.as_deref().and_then(|v| v.trim().parse::<usize>().ok()).filter(|&p| p >= 1) {
                    if let Some(next) = nodes.get(idx + 1) {
                        if next.control_type == UIA_TextControlTypeId.0 {
                            if let Ok(total) = next.name.trim().parse::<usize>() {
                                if total >= p {
                                    let end = (idx + 6).min(nodes.len());
                                    let has_nav_btn = nodes[idx + 1..end]
                                        .iter()
                                        .any(|b| b.control_type == UIA_ButtonControlTypeId.0);
                                    if has_nav_btn {
                                        page_info = Some((p, Some(total)));
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let (page, total_pages) = page_info.ok_or_else(|| "当前未打开 PDF 文档（未检测到页码控件）".to_string())?;
    Ok((file_name, page, total_pages))
}

fn clean_window_title(title: &str) -> String {
    let mut s = title.trim();
    for suffix in [" — PdfCraft Nightly", " — PdfCraft", " - PdfCraft Nightly", " - PdfCraft"] {
        if let Some(prefix) = s.strip_suffix(suffix) {
            s = prefix.trim();
            break;
        }
    }
    // Strip dirty indicator if present (e.g. "• " or "* ")
    s = s.trim_start_matches('•').trim_start_matches('*').trim();
    s.to_string()
}

pub fn read_active_pdf(target_hwnd: Option<HWND>) -> Result<ActivePdfInfo, String> {
    let (hwnd, pid, title) = if let Some(h) = target_hwnd {
        let (root, pid) = is_pdfcraft_hwnd(h).ok_or_else(|| "目标窗口不是 PdfCraft".to_string())?;
        let title = get_window_title(root);
        (root, pid, title)
    } else {
        let fg = unsafe { GetForegroundWindow() };
        if let Some((root, pid)) = is_pdfcraft_hwnd(fg) {
            let title = get_window_title(root);
            (root, pid, title)
        } else {
            find_pdfcraft_main_windows()
                .into_iter()
                .next()
                .ok_or_else(|| "未检测到正在运行的 PdfCraft 窗口".to_string())?
        }
    };

    let nodes = read_uia_nodes(hwnd)?;
    let (file_name, page, total_pages) = extract_tab_name_and_page(&nodes, &title)?;
    let exe_path = query_process_exe(pid);

    let full_path = resolve_full_path(pid, &file_name, total_pages, exe_path.as_deref())
        .ok_or_else(|| format!("已识别文件名「{file_name}」（第 {page} 页），但未能定位其磁盘完整路径"))?;

    Ok(ActivePdfInfo {
        path: full_path,
        file_name,
        page,
        total_pages,
    })
}

#[derive(Debug, Deserialize)]
struct RecentEntry {
    path: String,
    #[serde(default)]
    pages: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct LastViewEntry {
    path: String,
}

#[derive(Debug, Clone)]
struct PathCandidate {
    path: PathBuf,
    pages: Option<usize>,
}

fn names_match(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

fn path_matches_filename(path: &Path, file_name: &str) -> bool {
    path.file_name()
        .map(|n| names_match(&n.to_string_lossy(), file_name))
        .unwrap_or(false)
}

fn collect_candidates_from_config_toml_str(toml_str: &str) -> Vec<PathCandidate> {
    let mut out = Vec::new();
    let Ok(val) = toml_str.parse::<toml::Value>() else {
        return out;
    };

    if let Some(recent_json) = val
        .get("recent")
        .and_then(|t| t.get("recent"))
        .and_then(|v| v.as_str())
    {
        if let Ok(entries) = serde_json::from_str::<Vec<RecentEntry>>(recent_json) {
            for e in entries {
                if !e.path.is_empty() {
                    out.push(PathCandidate {
                        path: PathBuf::from(e.path),
                        pages: e.pages,
                    });
                }
            }
        }
    }

    if let Some(last_views_json) = val
        .get("layout")
        .and_then(|t| t.get("last_views"))
        .and_then(|v| v.as_str())
    {
        if let Ok(entries) = serde_json::from_str::<Vec<LastViewEntry>>(last_views_json) {
            for e in entries {
                if !e.path.is_empty() {
                    out.push(PathCandidate {
                        path: PathBuf::from(e.path),
                        pages: None,
                    });
                }
            }
        }
    }

    out
}

fn pick_best_candidate(
    candidates: Vec<PathCandidate>,
    file_name: &str,
    total_pages: Option<usize>,
    check_exists: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let matched: Vec<PathCandidate> = candidates
        .into_iter()
        .filter(|c| path_matches_filename(&c.path, file_name) && check_exists(&c.path))
        .collect();

    if let Some(tp) = total_pages {
        if let Some(exact) = matched.iter().find(|c| c.pages == Some(tp)) {
            return Some(exact.path.clone());
        }
    }
    matched.into_iter().next().map(|c| c.path)
}

fn config_toml_paths(exe_path: Option<&Path>) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(exe) = exe_path {
        if let Some(dir) = exe.parent() {
            let portable = dir.join("PdfCraftData").join("config.toml");
            if portable.is_file() {
                paths.push(portable);
            }
        }
    }
    if let Some(appdata) = std::env::var_os("APPDATA") {
        let p = PathBuf::from(appdata).join("PdfCraft").join("config.toml");
        if p.is_file() {
            paths.push(p);
        }
    }
    paths
}

fn resolve_from_config_toml(
    file_name: &str,
    total_pages: Option<usize>,
    exe_path: Option<&Path>,
) -> Option<PathBuf> {
    for cfg in config_toml_paths(exe_path) {
        if let Ok(text) = std::fs::read_to_string(&cfg) {
            let cands = collect_candidates_from_config_toml_str(&text);
            if let Some(found) = pick_best_candidate(cands, file_name, total_pages, |p| p.is_file()) {
                return Some(found);
            }
        }
    }
    None
}

fn resolve_from_app_ron(
    file_name: &str,
    total_pages: Option<usize>,
    exe_path: Option<&Path>,
) -> Option<PathBuf> {
    let mut ron_paths = Vec::new();
    if let Some(exe) = exe_path {
        if let Some(dir) = exe.parent() {
            ron_paths.push(dir.join("PdfCraftData").join("data").join("app.ron"));
        }
    }
    if let Some(appdata) = std::env::var_os("APPDATA") {
        ron_paths.push(PathBuf::from(appdata).join("PdfCraft").join("data").join("app.ron"));
    }

    for ron_path in ron_paths {
        let Ok(text) = std::fs::read_to_string(&ron_path) else {
            continue;
        };
        let Ok(top) = serde_json::from_str::<serde_json::Value>(&text) else {
            // `app.ron` uses JSON top-level object with RON values; ignore if non-JSON
            continue;
        };
        let Some(pc_str) = top.get("pdfcraft").and_then(|v| v.as_str()) else {
            continue;
        };
        let Ok(pc) = serde_json::from_str::<serde_json::Value>(pc_str) else {
            continue;
        };
        let mut cands = Vec::new();
        if let Some(arr) = pc.get("recent").and_then(|v| v.as_array()) {
            for item in arr {
                if let Some(p) = item.get("path").and_then(|v| v.as_str()) {
                    let pages = item.get("pages").and_then(|v| v.as_u64()).map(|n| n as usize);
                    cands.push(PathCandidate {
                        path: PathBuf::from(p),
                        pages,
                    });
                }
            }
        }
        if let Some(arr) = pc.get("last_views").and_then(|v| v.as_array()) {
            for item in arr {
                if let Some(p) = item.get("path").and_then(|v| v.as_str()) {
                    cands.push(PathCandidate {
                        path: PathBuf::from(p),
                        pages: None,
                    });
                }
            }
        }
        if let Some(found) = pick_best_candidate(cands, file_name, total_pages, |p| p.is_file()) {
            return Some(found);
        }
    }
    None
}

/// Query process command line via `NtQueryInformationProcess(..., ProcessCommandLineInformation = 60, ...)`.
fn query_process_command_line(pid: u32) -> Option<String> {
    #[repr(C)]
    struct UnicodeString {
        length: u16,
        maximum_length: u16,
        buffer: *mut u16,
    }
    type NtQueryInfoFn = unsafe extern "system" fn(
        windows::Win32::Foundation::HANDLE,
        u32,
        *mut core::ffi::c_void,
        u32,
        *mut u32,
    ) -> i32;

    unsafe {
        let ntdll_w = to_wide_null("ntdll.dll");
        let hmod = GetModuleHandleW(PCWSTR(ntdll_w.as_ptr())).ok()?;
        let proc = GetProcAddress(hmod, windows::core::s!("NtQueryInformationProcess"))?;
        let nt_query: NtQueryInfoFn = std::mem::transmute(proc);

        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut needed: u32 = 0;
        let _ = nt_query(handle, 60, std::ptr::null_mut(), 0, &mut needed);
        let buf_size = needed.max(4096) as usize;
        let mut buf = vec![0u8; buf_size];
        let status = nt_query(
            handle,
            60,
            buf.as_mut_ptr().cast(),
            buf.len() as u32,
            &mut needed,
        );
        let _ = CloseHandle(handle);
        if status < 0 {
            return None;
        }
        let us = &*(buf.as_ptr().cast::<UnicodeString>());
        if us.buffer.is_null() || us.length == 0 {
            return None;
        }
        let slice = std::slice::from_raw_parts(us.buffer, (us.length / 2) as usize);
        Some(String::from_utf16_lossy(slice))
    }
}

fn split_windows_cmdline(cmdline: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut chars = cmdline.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                in_quotes = !in_quotes;
            }
            c if c.is_whitespace() && !in_quotes => {
                if !current.is_empty() {
                    args.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(c),
        }
    }
    if !current.is_empty() {
        args.push(current);
    }
    args
}

fn resolve_from_process_cmdline(pid: u32, file_name: &str) -> Option<PathBuf> {
    let cmdline = query_process_command_line(pid)?;
    for arg in split_windows_cmdline(&cmdline).into_iter().skip(1) {
        if arg.starts_with("--") {
            continue;
        }
        let clean = arg.split('#').next().unwrap_or(&arg);
        let p = PathBuf::from(clean);
        if p.is_file() && path_matches_filename(&p, file_name) {
            return Some(p);
        }
    }
    None
}

fn resolve_from_windows_recent(file_name: &str) -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    let recent_dir = PathBuf::from(appdata).join("Microsoft").join("Windows").join("Recent");
    let entries = std::fs::read_dir(&recent_dir).ok()?;

    let stem = Path::new(file_name)
        .file_stem()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_else(|| file_name.to_ascii_lowercase());

    let mut lnks: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
            if !name.ends_with(".lnk") {
                return None;
            }
            if !name.contains(&stem) {
                return None;
            }
            let mtime = e
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .unwrap_or(std::time::UNIX_EPOCH);
            Some((mtime, path))
        })
        .collect();

    lnks.sort_by(|a, b| b.0.cmp(&a.0));

    let _com = ComGuard::init().ok()?;
    for (_, lnk_path) in lnks.into_iter().take(15) {
        if let Some(target) = resolve_lnk_target(&lnk_path) {
            if target.is_file() && path_matches_filename(&target, file_name) {
                return Some(target);
            }
        }
    }
    None
}

fn resolve_lnk_target(lnk_path: &Path) -> Option<PathBuf> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = link.cast().ok()?;
        let wide = to_wide_null(&lnk_path.to_string_lossy());
        persist.Load(PCWSTR(wide.as_ptr()), STGM_READ).ok()?;
        let mut buf = [0u16; MAX_PATH as usize * 4];
        link.GetPath(&mut buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)
            .ok()?;
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        if len == 0 {
            return None;
        }
        Some(PathBuf::from(String::from_utf16_lossy(&buf[..len])))
    }
}

pub fn resolve_full_path(
    pid: u32,
    file_name: &str,
    total_pages: Option<usize>,
    exe_path: Option<&Path>,
) -> Option<PathBuf> {
    // Tier 1: PdfCraft config.toml ([recent].recent and [layout].last_views)
    if let Some(p) = resolve_from_config_toml(file_name, total_pages, exe_path) {
        return Some(p);
    }
    // Tier 2: Process command line
    if let Some(p) = resolve_from_process_cmdline(pid, file_name) {
        return Some(p);
    }
    // Tier 3: Windows Recent .lnk files
    if let Some(p) = resolve_from_windows_recent(file_name) {
        return Some(p);
    }
    // Tier 4: app.ron fallback
    if let Some(p) = resolve_from_app_ron(file_name, total_pages, exe_path) {
        return Some(p);
    }
    None
}

#[allow(dead_code)]
fn _keep_pwstr(_: PWSTR) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_config_toml_and_disambiguates_by_page_count() {
        let sample = r#"
schema_version = 1

[layout]
last_views = '[{"path":"D:\\Other\\doc.pdf","page":1},{"path":"F:\\Books\\doc.pdf","page":5}]'

[recent]
recent = '[{"name":"doc.pdf","path":"D:\\Other\\doc.pdf","pages":12,"size":100},{"name":"doc.pdf","path":"F:\\Books\\doc.pdf","pages":270,"size":200}]'
"#;
        let cands = collect_candidates_from_config_toml_str(sample);
        assert_eq!(cands.len(), 4);

        let picked = pick_best_candidate(cands.clone(), "doc.pdf", Some(270), |_| true);
        assert_eq!(picked, Some(PathBuf::from(r"F:\Books\doc.pdf")));

        let picked_first = pick_best_candidate(cands, "doc.pdf", None, |_| true);
        assert_eq!(picked_first, Some(PathBuf::from(r"D:\Other\doc.pdf")));
    }

    #[test]
    fn cleans_window_title_fallback() {
        assert_eq!(
            clean_window_title("示例文档 必修1.pdf — PdfCraft"),
            "示例文档 必修1.pdf"
        );
        assert_eq!(
            clean_window_title("• manual.pdf — PdfCraft Nightly"),
            "manual.pdf"
        );
    }
}
