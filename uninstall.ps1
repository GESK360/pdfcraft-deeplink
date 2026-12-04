$ErrorActionPreference = "Stop"

Write-Host "1. 停止 pdfcraft-deeplink 进程..."
Get-Process -Name "pdfcraft-deeplink" -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 300

$InstallDir = Join-Path $env:LOCALAPPDATA "PdfCraftDeepLink"
$TargetExe = Join-Path $InstallDir "pdfcraft-deeplink.exe"

if (Test-Path $TargetExe) {
    Write-Host "2. 注销 pdfcraft:// 协议与开机自启..."
    & $TargetExe --uninstall | Out-Host
    Write-Host "3. 删除安装目录 $InstallDir ..."
    Remove-Item -Path $InstallDir -Recurse -Force -ErrorAction SilentlyContinue
} else {
    Write-Host "未找到已安装的 exe，尝试清理注册表..."
    Remove-Item -Path "HKCU:\Software\Classes\pdfcraft" -Recurse -Force -ErrorAction SilentlyContinue
    Remove-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run" -Name "PdfCraftDeepLink" -ErrorAction SilentlyContinue
}

Write-Host "卸载完成。"
