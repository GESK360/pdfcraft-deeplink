use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, KEY_WRITE,
    REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub right_click_bar: bool,
    pub pdfcraft_exe_override: Option<String>,
    pub last_known_pdfcraft_exe: Option<String>,
    pub default_markdown: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            right_click_bar: true,
            pdfcraft_exe_override: None,
            last_known_pdfcraft_exe: None,
            default_markdown: false,
        }
    }
}

pub fn config_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA")
        .filter(|v| !v.is_empty())
        .map(|d| PathBuf::from(d).join("PdfCraftDeepLink").join("config.json"))
}

pub fn load_config() -> AppConfig {
    let Some(path) = config_path() else {
        return AppConfig::default();
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        return AppConfig::default();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

pub fn save_config(cfg: &AppConfig) -> Result<(), String> {
    let path = config_path().ok_or_else(|| "无法定位 APPDATA 目录".to_string())?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建配置目录失败: {e}"))?;
    }
    let json = serde_json::to_string_pretty(cfg).map_err(|e| format!("序列化配置失败: {e}"))?;
    std::fs::write(&path, json).map_err(|e| format!("写入配置失败: {e}"))
}

pub fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_bytes(s: &str) -> Vec<u8> {
    let w = to_wide_null(s);
    let mut bytes = Vec::with_capacity(w.len() * 2);
    for u in w {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    bytes
}

struct HKeyGuard(HKEY);
impl Drop for HKeyGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }
}

fn set_hkcu_sz(subkey: &str, value_name: Option<&str>, data: &str) -> Result<(), String> {
    let subkey_w = to_wide_null(subkey);
    let mut hkey = HKEY::default();
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            0,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(format!("RegCreateKeyExW({subkey}) 失败: {:?}", status));
    }
    let _guard = HKeyGuard(hkey);
    let name_w = value_name.map(to_wide_null);
    let name_ptr = name_w
        .as_ref()
        .map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr()));
    let bytes = wide_bytes(data);
    let status = unsafe { RegSetValueExW(hkey, name_ptr, 0, REG_SZ, Some(&bytes)) };
    if status != ERROR_SUCCESS {
        return Err(format!("RegSetValueExW({subkey}) 失败: {:?}", status));
    }
    Ok(())
}

pub fn read_reg_sz(root: HKEY, subkey: &str, value_name: Option<&str>) -> Option<String> {
    let subkey_w = to_wide_null(subkey);
    let mut hkey = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            root,
            PCWSTR(subkey_w.as_ptr()),
            0,
            KEY_QUERY_VALUE,
            &mut hkey,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let _guard = HKeyGuard(hkey);
    let name_w = value_name.map(to_wide_null);
    let name_ptr = name_w
        .as_ref()
        .map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr()));
    let mut reg_type = REG_VALUE_TYPE::default();
    let mut size: u32 = 0;
    let status = unsafe {
        RegQueryValueExW(hkey, name_ptr, None, Some(&mut reg_type), None, Some(&mut size))
    };
    if status != ERROR_SUCCESS || size == 0 {
        return None;
    }
    let mut buf = vec![0u8; size as usize + 2];
    let mut actual_size = buf.len() as u32;
    let status = unsafe {
        RegQueryValueExW(
            hkey,
            name_ptr,
            None,
            Some(&mut reg_type),
            Some(buf.as_mut_ptr()),
            Some(&mut actual_size),
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let byte_len = (actual_size as usize).min(buf.len()) & !1;
    let u16s: Vec<u16> = buf[..byte_len]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&u| u != 0)
        .collect();
    Some(String::from_utf16_lossy(&u16s))
}

const PROTOCOL_ROOT: &str = r"Software\Classes\pdfcraft";
const PROTOCOL_ICON: &str = r"Software\Classes\pdfcraft\DefaultIcon";
const PROTOCOL_CMD: &str = r"Software\Classes\pdfcraft\shell\open\command";
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "PdfCraftDeepLink";

pub fn expected_protocol_command(exe_path: &Path) -> String {
    format!("\"{}\" --open \"%1\"", exe_path.display())
}

pub fn register_protocol(exe_path: &Path) -> Result<(), String> {
    set_hkcu_sz(PROTOCOL_ROOT, None, "URL:PdfCraft Deep Link Protocol")?;
    set_hkcu_sz(PROTOCOL_ROOT, Some("URL Protocol"), "")?;
    set_hkcu_sz(PROTOCOL_ICON, None, &format!("{},0", exe_path.display()))?;
    set_hkcu_sz(PROTOCOL_CMD, None, &expected_protocol_command(exe_path))?;
    Ok(())
}

pub fn unregister_protocol() -> Result<(), String> {
    let subkey_w = to_wide_null(PROTOCOL_ROOT);
    let status = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(subkey_w.as_ptr())) };
    // Ignore ERROR_FILE_NOT_FOUND (2)
    if status != ERROR_SUCCESS && status.0 != 2 {
        return Err(format!("删除协议注册表项失败: {:?}", status));
    }
    Ok(())
}

pub fn is_protocol_registered(exe_path: &Path) -> bool {
    let Some(actual) = read_reg_sz(HKEY_CURRENT_USER, PROTOCOL_CMD, None) else {
        return false;
    };
    actual.eq_ignore_ascii_case(&expected_protocol_command(exe_path))
}

pub fn current_protocol_command() -> Option<String> {
    read_reg_sz(HKEY_CURRENT_USER, PROTOCOL_CMD, None)
}

pub fn is_autostart_enabled() -> bool {
    read_reg_sz(HKEY_CURRENT_USER, RUN_KEY, Some(RUN_VALUE)).is_some()
}

pub fn set_autostart(exe_path: &Path, enabled: bool) -> Result<(), String> {
    if enabled {
        set_hkcu_sz(RUN_KEY, Some(RUN_VALUE), &format!("\"{}\"", exe_path.display()))
    } else {
        let subkey_w = to_wide_null(RUN_KEY);
        let mut hkey = HKEY::default();
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey_w.as_ptr()),
                0,
                KEY_SET_VALUE,
                &mut hkey,
            )
        };
        if status.0 == 2 {
            return Ok(());
        }
        if status != ERROR_SUCCESS {
            return Err(format!("打开 Run 键失败: {:?}", status));
        }
        let _guard = HKeyGuard(hkey);
        let val_w = to_wide_null(RUN_VALUE);
        let status = unsafe { RegDeleteValueW(hkey, PCWSTR(val_w.as_ptr())) };
        if status != ERROR_SUCCESS && status.0 != 2 {
            return Err(format!("删除自启项失败: {:?}", status));
        }
        Ok(())
    }
}

/// Read Windows theme preference (`true` = light, `false` = dark).
pub fn is_windows_light_theme() -> bool {
    let subkey_w = to_wide_null(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let val_w = to_wide_null("AppsUseLightTheme");
    let mut hkey = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            0,
            KEY_QUERY_VALUE,
            &mut hkey,
        )
    };
    if status != ERROR_SUCCESS {
        return true;
    }
    let _guard = HKeyGuard(hkey);
    let mut data: u32 = 1;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;
    let mut reg_type = REG_VALUE_TYPE::default();
    let status = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(val_w.as_ptr()),
            None,
            Some(&mut reg_type),
            Some((&mut data as *mut u32).cast::<u8>()),
            Some(&mut size),
        )
    };
    if status == ERROR_SUCCESS {
        data != 0
    } else {
        true
    }
}

#[allow(dead_code)]
fn _keep_pwstr_unused(_: PWSTR) {}
