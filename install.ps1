$ErrorActionPreference = "Stop"

$Root = Split-Path -Parent $MyInvocation.MyCommand.Path
Set-Location $Root

Write-Host "1. 停止旧的 pdfcraft-deeplink 进程..."
Get-Process -Name "pdfcraft-deeplink" -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 300

Write-Host "2. 编译 Release 版本..."
cargo build --release
if ($LASTEXITCODE -ne 0) {
    throw "cargo build --release 失败"
}

$InstallDir = Join-Path $env:LOCALAPPDATA "PdfCraftDeepLink"
New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
$TargetExe = Join-Path $InstallDir "pdfcraft-deeplink.exe"

Write-Host "3. 复制到 $TargetExe ..."
Copy-Item -Path (Join-Path $Root "target\release\pdfcraft-deeplink.exe") -Destination $TargetExe -Force

Write-Host "4. 注册 pdfcraft:// 协议与开机自启..."
& $TargetExe --install-autostart | Out-Host
if ($LASTEXITCODE -ne 0) {
    throw "注册协议失败"
}

Write-Host "5. 启动后台托盘插件..."
Start-Process -FilePath $TargetExe -WindowStyle Hidden

Write-Host "安装完成！现在可以在 PdfCraft 中右键或按 Ctrl+Shift+L 复制当前页 Deep Link。"
