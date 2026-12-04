# PdfCraft Deep Link 插件 (`pdfcraft-deeplink`)

一个轻量、原生编译、不修改 PdfCraft 本体文件的 Windows 伴侣插件：**PdfCraft 无论如何自动更新都不会失效**。

## 功能特点

1. **右键悬浮复制条（不遮挡原生菜单）**
   - 在 PdfCraft 窗口内右键时，会在鼠标上方弹出非抢占焦点的悬浮条：
     - **`复制第 N 页链接`**：复制纯链接 `pdfcraft://open?file=...&page=N`
     - **`MD`**：复制 Markdown 链接 `[文件名 P.N](pdfcraft://open?file=...&page=N)`
   - 不会覆盖或拦截 PdfCraft 原生右键菜单，左键点击外部、滚轮滚动、切出窗口或超时后自动隐藏。

2. **快捷键一键复制 (`Ctrl+Shift+L`)**
   - 仅当 PdfCraft 在前台时生效，不占用其他软件的全局快捷键。

3. **自定义协议唤起 (`pdfcraft://`)**
   - 在任何软件（Obsidian、Notion、飞书、浏览器、Markdown 笔记等）中点击 `pdfcraft://open?file=...&page=N`：
     - PdfCraft 未启动时：自动探测 `pdfcraft.exe` 并启动跳转到对应页。
     - PdfCraft 已运行但未打开该文件时：通过单实例通道打开新标签页并跳转。
     - 该 PDF 已打开时：直接切换回该标签页、跳到对应页并置前窗口。

## 为什么 PdfCraft 更新不会失效？

- 本插件**不修改** `PdfCraft` 安装目录及 `pdfcraft.exe` 二进制文件。
- 协议注册在当前用户注册表 `HKCU\Software\Classes\pdfcraft`，调用位于 `%LOCALAPPDATA%\PdfCraftDeepLink\pdfcraft-deeplink.exe` 的独立处理程序；每次唤起时动态探测当前最新的 `pdfcraft.exe` 路径（并自动记住运行过的路径），并传入 PdfCraft 原生支持的 `<文件路径>#page=<页码>` 参数。
- 读取当前文档与页码通过 Windows UI Automation (AccessKit) + PdfCraft `config.toml` / 进程命令行实现，与具体安装路径和版本号解耦。

## 安装方式

### 方式一：下载即用（GitHub Release）

1. 前往 [Releases](https://github.com/GESK360/pdfcraft-deeplink/releases) 下载 `pdfcraft-deeplink.exe`。
2. 将其放到任意固定目录（推荐 `%LOCALAPPDATA%\PdfCraftDeepLink\pdfcraft-deeplink.exe`）。
3. 在终端执行一次注册（或直接运行一次后通过系统托盘开启自启）：
   ```powershell
   .\pdfcraft-deeplink.exe --install-autostart
   Start-Process .\pdfcraft-deeplink.exe
   ```

### 方式二：从源码编译安装（需 Rust 工具链）

- **安装 / 更新后重新部署**：运行 `.\install.ps1`
- **卸载**：运行 `.\uninstall.ps1`

## 常用 CLI 调试命令

```powershell
.\pdfcraft-deeplink.exe --status     # 查看识别到的 PdfCraft 路径和注册状态
.\pdfcraft-deeplink.exe --test-read  # 读取当前打开的 PDF 路径和页码
```
