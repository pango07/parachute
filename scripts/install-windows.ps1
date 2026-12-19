<#
.SYNOPSIS
Installs Parachute for the current user from the folder this script is in.

.DESCRIPTION
Copies parachute.exe, and any DLLs beside it, to
%LOCALAPPDATA%\Programs\Parachute, adds a Start menu shortcut, checks for the
Microsoft Edge WebView2 Runtime, and offers to save your OpenAI API key in
Windows Credential Manager. The key is passed to parachute.exe on its standard
input; nothing secret is written to disk or to a command line.

Run it from the unzipped Parachute-windows folder:

    powershell -ExecutionPolicy Bypass -File .\install-windows.ps1

.PARAMETER SkipKey
Do not offer to save the API key.
#>
[CmdletBinding()]
param([switch]$SkipKey)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$source = $PSScriptRoot
if (-not (Test-Path (Join-Path $source 'parachute.exe'))) {
    throw "parachute.exe is not next to this script in $source. Run it from the unzipped Parachute-windows folder."
}
$dest = Join-Path $env:LOCALAPPDATA 'Programs\Parachute'
$exe = Join-Path $dest 'parachute.exe'

# A running copy holds its exe open, so it cannot be replaced.
$running = @(Get-Process -Name parachute -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $exe })
if ($running.Count -gt 0) {
    Write-Host 'Quitting the running Parachute...'
    $running | Stop-Process -Force
    $running | Wait-Process -Timeout 10 -ErrorAction SilentlyContinue
}

New-Item -ItemType Directory -Force -Path $dest | Out-Null
Get-ChildItem -Path $source -File | Where-Object { $_.Extension -ne '.ps1' } | Copy-Item -Destination $dest -Force
Write-Host "Installed to $dest"

$programs = [Environment]::GetFolderPath('Programs')
$link = Join-Path $programs 'Parachute.lnk'
$shell = New-Object -ComObject WScript.Shell
$shortcut = $shell.CreateShortcut($link)
$shortcut.TargetPath = $exe
$shortcut.WorkingDirectory = $dest
$shortcut.IconLocation = "$exe,0"
$shortcut.Description = 'Parachute: computer use by voice'
$shortcut.Save()
Write-Host "Added Parachute to the Start menu ($link)"

# The Evergreen WebView2 Runtime registers its version (pv) per machine or per user.
$webview = '{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}'
$versions = foreach ($key in @(
        "HKLM:\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\$webview",
        "HKLM:\SOFTWARE\Microsoft\EdgeUpdate\Clients\$webview",
        "HKCU:\Software\Microsoft\EdgeUpdate\Clients\$webview")) {
    $pv = $null
    try { $pv = Get-ItemPropertyValue -Path $key -Name pv } catch { }
    if ($pv -and $pv -ne '0.0.0.0') { $pv }
}
if ($versions) {
    Write-Host "WebView2 Runtime $(@($versions)[0]) is installed."
} else {
    Write-Warning ("The Microsoft Edge WebView2 Runtime is missing. Parachute's windows need it.`n" +
        "Install the Evergreen Bootstrapper from https://go.microsoft.com/fwlink/p/?LinkId=2124703`n" +
        "(or see https://developer.microsoft.com/microsoft-edge/webview2/), then start Parachute.")
}

if (-not $SkipKey) {
    $answer = Read-Host 'Save your OpenAI API key in Windows Credential Manager now? [Y/n]'
    if ($answer -eq '' -or $answer -match '^(y|yes)$') {
        $secure = Read-Host 'OpenAI API key (typing is hidden)' -AsSecureString
        $key = [System.Net.NetworkCredential]::new('', $secure).Password
        if ([string]::IsNullOrWhiteSpace($key)) {
            Write-Warning "No key entered. Parachute's setup asks for it when it starts."
        } else {
            $start = [System.Diagnostics.ProcessStartInfo]::new($exe, 'auth')
            $start.UseShellExecute = $false
            $start.CreateNoWindow = $true
            $start.RedirectStandardInput = $true
            $start.RedirectStandardError = $true
            $start.StandardErrorEncoding = [System.Text.Encoding]::UTF8
            $auth = [System.Diagnostics.Process]::Start($start)
            $auth.StandardInput.WriteLine($key)
            $auth.StandardInput.Close()
            $key = $null
            $said = $auth.StandardError.ReadToEnd()
            $auth.WaitForExit()
            $said = ($said -split "`r?`n" | Where-Object { $_ -and $_ -notmatch '^Paste your' }) -join "`n"
            if ($auth.ExitCode -eq 0) {
                Write-Host $said
            } else {
                Write-Warning "Could not save the key (exit code $($auth.ExitCode)). $said`nParachute's setup asks for it when it starts."
            }
        }
        $secure.Dispose()
    }
}

if (Test-Path Env:OPENAI_API_KEY) {
    Write-Host 'Note: OPENAI_API_KEY is set in your environment, and Parachute uses it before the saved key.'
}

$answer = Read-Host 'Start Parachute now? [Y/n]'
if ($answer -eq '' -or $answer -match '^(y|yes)$') {
    Write-Host 'Parachute is not code-signed yet. If SmartScreen says "Windows protected your PC", click More info, then Run anyway.'
    Start-Process -FilePath $exe -WorkingDirectory $dest
}
Write-Host 'Done. Parachute is in the Start menu.'
