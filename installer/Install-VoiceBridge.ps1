#requires -Version 5.1
<#
.SYNOPSIS
    Установщик VoiceBridge: копирует программу, ставит VB-Cable (при необходимости),
    разворачивает локальный Kokoro TTS-сервер (Python venv + модели), проверяет
    доступность сети и интерактивно настраивает config.toml под конкретный ПК.

.DESCRIPTION
    Требования: Windows 10/11 x64, установленный Python 3.11+ (рекомендуется 3.14),
    интернет (скачиваются VB-Cable, pip-пакеты и модели Kokoro).
    Права администратора нужны только для установки драйвера VB-Cable — скрипт
    запросит UAC отдельно на этом шаге.

.PARAMETER InstallDir
    Папка установки VoiceBridge (по умолчанию C:\Tools\VoiceBridge).

.PARAMETER KokoroDir
    Папка Kokoro TTS-сервера (по умолчанию C:\Tools\kokoro-tts).

.PARAMETER SkipDriver
    Не проверять/не устанавливать VB-Cable.

.PARAMETER SkipKokoro
    Не устанавливать Kokoro (venv, зависимости, модели, smoke-тест).

.PARAMETER SkipConfig
    Не запускать интерактивную настройку config.toml.

.PARAMETER DryRun
    Только проверить окружение и показать план действий, ничего не изменяя.

.PARAMETER NoPause
    Не ждать нажатия Enter в конце (для запуска из других скриптов).

.EXAMPLE
    .\Install-VoiceBridge.ps1 -DryRun
    Проверить скрипт и окружение без установки.

.EXAMPLE
    .\Install-VoiceBridge.ps1 -InstallDir 'D:\Apps\VoiceBridge' -KokoroDir 'D:\Apps\kokoro-tts'
#>
[CmdletBinding()]
param(
    [string]$InstallDir = 'C:\Tools\VoiceBridge',
    [string]$KokoroDir = 'C:\Tools\kokoro-tts',
    [switch]$SkipDriver,
    [switch]$SkipKokoro,
    [switch]$SkipConfig,
    [switch]$DryRun,
    [switch]$NoPause
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

$script:LogFile = Join-Path $env:LOCALAPPDATA 'VoiceBridge-install.log'
$script:FailCount = 0
$script:DryRunMode = [bool]$DryRun

# ---------------------------------------------------------------------------
# Утилиты
# ---------------------------------------------------------------------------

function Write-Log {
    param([string]$Message, [string]$Level = 'INFO')
    $line = '{0} [{1}] {2}' -f (Get-Date -Format 'yyyy-MM-dd HH:mm:ss'), $Level, $Message
    switch ($Level) {
        'ERROR' { Write-Host $line -ForegroundColor Red }
        'WARN'  { Write-Host $line -ForegroundColor Yellow }
        'OK'    { Write-Host $line -ForegroundColor Green }
        'STEP'  { Write-Host ''; Write-Host $line -ForegroundColor Cyan }
        default { Write-Host $line }
    }
    if (-not $script:DryRunMode) {
        try { Add-Content -Path $script:LogFile -Value $line -Encoding UTF8 -ErrorAction SilentlyContinue } catch { }
    }
}

function Write-Section([string]$Title) {
    Write-Log ("=== " + $Title + " ===") 'STEP'
}

function Test-IsAdmin {
    $id = [Security.Principal.WindowsIdentity]::GetCurrent()
    $p = New-Object Security.Principal.WindowsPrincipal($id)
    return $p.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Test-PortOpen {
    param([string]$ComputerName = '127.0.0.1', [int]$Port, [int]$TimeoutMs = 400)
    $client = New-Object System.Net.Sockets.TcpClient
    try {
        $iar = $client.BeginConnect($ComputerName, $Port, $null, $null)
        if (-not $iar.AsyncWaitHandle.WaitOne($TimeoutMs, $false)) { return $false }
        $client.EndConnect($iar)
        return $true
    } catch {
        return $false
    } finally {
        $client.Close()
    }
}

function Test-UrlReachable {
    param([string]$Url, [int]$TimeoutSec = 6)
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    try {
        $curl = Get-Command curl.exe -ErrorAction SilentlyContinue
        if ($curl) {
            $code = & $curl.Source -s -o NUL -I --max-time $TimeoutSec -w '%{http_code}' $Url 2>$null
            $sw.Stop()
            $code = ("$code" -replace '\D', '')
            if ($code -and [int]$code -gt 0) {
                return [pscustomobject]@{ Ok = $true; Code = [int]$code; Ms = $sw.ElapsedMilliseconds; Error = '' }
            }
            return [pscustomobject]@{ Ok = $false; Code = 0; Ms = $sw.ElapsedMilliseconds; Error = 'no response' }
        }
        $req = [System.Net.HttpWebRequest]::Create($Url)
        $req.Method = 'HEAD'
        $req.Timeout = $TimeoutSec * 1000
        $req.Proxy = $null
        $req.AllowAutoRedirect = $true
        $resp = $req.GetResponse()
        $code = [int]$resp.StatusCode
        $resp.Close()
        $sw.Stop()
        return [pscustomobject]@{ Ok = $true; Code = $code; Ms = $sw.ElapsedMilliseconds; Error = '' }
    } catch [System.Net.WebException] {
        $sw.Stop()
        $resp = $_.Exception.Response
        if ($resp) {
            $code = [int]$resp.StatusCode
            return [pscustomobject]@{ Ok = $true; Code = $code; Ms = $sw.ElapsedMilliseconds; Error = '' }
        }
        return [pscustomobject]@{ Ok = $false; Code = 0; Ms = $sw.ElapsedMilliseconds; Error = $_.Exception.Message }
    } catch {
        $sw.Stop()
        return [pscustomobject]@{ Ok = $false; Code = 0; Ms = $sw.ElapsedMilliseconds; Error = $_.Exception.Message }
    }
}

function Get-PayloadPaths {
    $root = $PSScriptRoot
    $payload = Join-Path $root 'payload'
    $vbDir = Join-Path $payload 'voicebridge'
    $kkDir = Join-Path $payload 'kokoro'
    $cfgTemplate = Join-Path $payload 'config.template.toml'
    $help = Join-Path $root 'HELP.md'
    if (-not (Test-Path $help)) { $help = Join-Path (Split-Path $root -Parent) 'HELP.md' }
    if (-not (Test-Path (Join-Path $vbDir 'VoiceBridge.exe'))) {
        throw "Не найдены файлы VoiceBridge в '$vbDir'. Распакуйте установщик целиком (папка payload должна лежать рядом со скриптом)."
    }
    if (-not $SkipKokoro -and -not (Test-Path (Join-Path $kkDir 'server.py'))) {
        throw "Не найдены файлы Kokoro в '$kkDir'. Распакуйте установщик целиком."
    }
    if (-not (Test-Path $cfgTemplate)) { throw "Не найден шаблон конфигурации '$cfgTemplate'." }
    return [pscustomobject]@{
        Payload = $payload
        VoiceBridge = $vbDir
        Kokoro = $kkDir
        ConfigTemplate = $cfgTemplate
        Help = $help
    }
}

function Find-PythonExe {
    $candidates = New-Object System.Collections.Generic.List[object]
    $pyLauncher = Get-Command py.exe -ErrorAction SilentlyContinue
    if ($pyLauncher) {
        foreach ($verArg in @('-3.14', '-3')) {
            $candidates.Add([pscustomobject]@{ Exe = $pyLauncher.Source; Args = @($verArg) }) | Out-Null
        }
    }
    foreach ($name in @('python.exe', 'python3.exe')) {
        $cmd = Get-Command $name -ErrorAction SilentlyContinue
        if ($cmd) { $candidates.Add([pscustomobject]@{ Exe = $cmd.Source; Args = @() }) | Out-Null }
    }

    $best = $null
    $seen = @{}
    foreach ($c in $candidates) {
        try {
            $out = & $c.Exe @($c.Args + @('-c', "import sys; print(str(sys.version_info[0])+'.'+str(sys.version_info[1])+'|'+sys.executable)")) 2>$null
            if (-not $out) { continue }
            $line = ($out | Select-Object -First 1).ToString().Trim()
            if ($line -notmatch '^(\d+)\.(\d+)\|(.+)$') { continue }
            $major = [int]$Matches[1]; $minor = [int]$Matches[2]; $exePath = $Matches[3]
            if (-not (Test-Path $exePath)) { continue }
            $key = $exePath.ToLowerInvariant()
            if ($seen.ContainsKey($key)) { continue }
            $seen[$key] = $true
            $ver = [version]("$major.$minor")
            if ($ver -lt [version]'3.11') { continue }
            $item = [pscustomobject]@{ Exe = $exePath; Version = $ver; Major = $major; Minor = $minor }
            if (-not $best -or $item.Version -gt $best.Version) { $best = $item }
        } catch { }
    }
    return $best
}

function Copy-WithBackup {
    param([string]$Source, [string]$Destination, [switch]$BackupExisting)
    $dir = Split-Path $Destination -Parent
    if (-not (Test-Path $dir)) { New-Item -ItemType Directory -Path $dir -Force | Out-Null }
    if ($BackupExisting -and (Test-Path $Destination)) {
        $bak = $Destination + '.bak-' + (Get-Date -Format 'yyyyMMdd-HHmmss')
        Copy-Item -LiteralPath $Destination -Destination $bak -Force
        Write-Log ("Сделан бэкап: $bak")
    }
    Copy-Item -LiteralPath $Source -Destination $Destination -Force
}

function Download-File {
    param([string]$Url, [string]$Destination, [long]$ExpectedSize = 0, [string]$Title = '')
    $dir = Split-Path $Destination -Parent
    if (-not (Test-Path $dir)) { New-Item -ItemType Directory -Path $dir -Force | Out-Null }
    if (Test-Path $Destination) {
        $sz = (Get-Item $Destination).Length
        if ($ExpectedSize -gt 0 -and $sz -eq $ExpectedSize) {
            Write-Log ("Уже скачано: $(Split-Path $Destination -Leaf) ($([math]::Round($sz/1MB,1)) МБ) — пропускаем")
            return $true
        }
        if ($ExpectedSize -eq 0 -and $sz -gt 0) {
            Write-Log ("Файл уже есть: $(Split-Path $Destination -Leaf) — пропускаем")
            return $true
        }
        Remove-Item $Destination -Force -ErrorAction SilentlyContinue
    }
    if ($DryRun) {
        Write-Log ("[DryRun] скачали бы $Url -> $Destination")
        return $true
    }
    $name = Split-Path $Destination -Leaf
    Write-Log ("Скачивание $name $(if($Title){"($Title)"}) ...")
    $curl = Get-Command curl.exe -ErrorAction SilentlyContinue
    $ok = $false
    if ($curl) {
        & $curl.Source -L --fail --retry 3 --retry-delay 2 -C - -o $Destination $Url 2>$null | Out-Null
        $ok = ($LASTEXITCODE -eq 0)
    }
    if (-not $ok) {
        try {
            Invoke-WebRequest -Uri $Url -OutFile $Destination -UseBasicParsing -TimeoutSec 180 | Out-Null
            $ok = $true
        } catch {
            Write-Log ("Ошибка скачивания ${name}: $($_.Exception.Message)") 'ERROR'
            return $false
        }
    }
    if (-not (Test-Path $Destination)) { return $false }
    $sz = (Get-Item $Destination).Length
    if ($ExpectedSize -gt 0 -and $sz -ne $ExpectedSize) {
        Write-Log ("Размер $name не совпал: получено $sz байт, ожидалось $ExpectedSize. Файл будет удалён.") 'ERROR'
        Remove-Item $Destination -Force -ErrorAction SilentlyContinue
        return $false
    }
    if ($sz -lt 1024) {
        Write-Log ("Файл $name подозрительно мал ($sz байт) — удалён.") 'ERROR'
        Remove-Item $Destination -Force -ErrorAction SilentlyContinue
        return $false
    }
    Write-Log ("Скачано: $name ($([math]::Round($sz/1MB,1)) МБ)") 'OK'
    return $true
}

# ---------------------------------------------------------------------------
# Аудиоустройства (реестр MMDevices, без admin)
# ---------------------------------------------------------------------------

function Get-AudioEndpoints {
    param([ValidateSet('Render', 'Capture')][string]$Flow)
    $result = New-Object System.Collections.Generic.List[object]
    $root = "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\$Flow"
    if (-not (Test-Path $root)) { return $result }
    foreach ($key in Get-ChildItem $root -ErrorAction SilentlyContinue) {
        try {
            $state = $null
            foreach ($stateName in @('DeviceState', 'State')) {
                $sv = (Get-ItemProperty -LiteralPath $key.PSPath -Name $stateName -ErrorAction SilentlyContinue).$stateName
                if ($null -ne $sv) { $state = [int]$sv; break }
            }
            if ($state -ne 1) { continue } # 1 = активное (подключённое) устройство
            $propPath = Join-Path $key.PSPath 'Properties'
            if (-not (Test-Path $propPath)) { continue }
            $props = Get-ItemProperty -LiteralPath $propPath -ErrorAction Stop
            $getProp = {
                param($pattern)
                $p = $props.PSObject.Properties | Where-Object { $_.Name -like $pattern } | Select-Object -First 1
                if ($p -and $p.Value) { return ("$($p.Value)" -replace "`0", '').Trim() }
                return ''
            }
            # PKEY_Device_FriendlyName иногда отсутствует в реестре — тогда Windows
            # составляет имя как "<DeviceDesc> (<DeviceInterface_FriendlyName>)",
            # именно так его отдаёт WASAPI/cpal приложению.
            $friendly = & $getProp '{a45c254e-df1c-4efd-8020-67d146a850e0},14'
            if (-not $friendly) {
                $desc = & $getProp '{a45c254e-df1c-4efd-8020-67d146a850e0},2'
                $iface = & $getProp '{b3f8fa53-0004-438e-9003-51a46e139bfc},6'
                if ($desc -and $iface -and $iface -ne $desc) { $friendly = "$desc ($iface)" }
                elseif ($desc) { $friendly = $desc }
            }
            if ($friendly) {
                $result.Add([pscustomobject]@{ Name = $friendly; Id = $key.PSChildName }) | Out-Null
            }
        } catch { }
    }
    return @($result | Sort-Object Name -Unique)
}

# ---------------------------------------------------------------------------
# Работа с TOML (аккуратная построчная правка, без внешних парсеров)
# ---------------------------------------------------------------------------

function ConvertTo-TomlString {
    param([string]$Value)
    $escaped = $Value.Replace('\', '\\').Replace('"', '\"')
    return '"' + $escaped + '"'
}

function Set-TopValue {
    param([string]$Text, [string]$Key, [string]$TomlValue)
    $pattern = '(?m)^' + [regex]::Escape($Key) + '\s*=.*$'
    $replacement = "$Key = $TomlValue"
    if ([regex]::IsMatch($Text, $pattern)) {
        return [regex]::Replace($Text, $pattern, [System.Text.RegularExpressions.MatchEvaluator]{ param($m) $replacement }, 1)
    }
    return $Text
}

function Get-TopValue {
    param([string]$Text, [string]$Key)
    $m = [regex]::Match($Text, '(?m)^' + [regex]::Escape($Key) + '\s*=\s*(.+?)\s*$')
    if (-not $m.Success) { return '' }
    $v = $m.Groups[1].Value.Trim()
    if ($v -match '^"(.*)"$') { return $Matches[1].Replace('\"', '"').Replace('\\', '\') }
    if ($v -match "^'(.*)'$") { return $Matches[1] }
    return $v
}

function Set-SectionValue {
    param([string]$Text, [string]$Section, [string]$Key, [string]$TomlValue)
    $lines = $Text -split "`r?`n"
    $inSection = $false
    $headerIndex = -1
    $replaced = $false
    for ($i = 0; $i -lt $lines.Count; $i++) {
        $l = $lines[$i]
        if ($l -match '^\s*\[([^\]]+)\]\s*$') {
            $inSection = ($Matches[1].Trim() -eq $Section)
            if ($inSection) { $headerIndex = $i }
            continue
        }
        if ($inSection -and $l -match ('^\s*' + [regex]::Escape($Key) + '\s*=')) {
            $lines[$i] = "$Key = $TomlValue"
            $replaced = $true
            break
        }
    }
    if (-not $replaced -and $headerIndex -ge 0) {
        $newLines = New-Object System.Collections.Generic.List[string]
        for ($i = 0; $i -lt $lines.Count; $i++) {
            $newLines.Add($lines[$i])
            if ($i -eq $headerIndex) { $newLines.Add("$Key = $TomlValue") }
        }
        return ($newLines -join "`r`n")
    }
    return ($lines -join "`r`n")
}

function Get-SectionValue {
    param([string]$Text, [string]$Section, [string]$Key)
    $lines = $Text -split "`r?`n"
    $inSection = $false
    foreach ($l in $lines) {
        if ($l -match '^\s*\[([^\]]+)\]\s*$') {
            $inSection = ($Matches[1].Trim() -eq $Section)
            continue
        }
        if ($inSection -and $l -match ('^\s*' + [regex]::Escape($Key) + '\s*=\s*(.+?)\s*$')) {
            $v = $Matches[1].Trim()
            if ($v -match '^"(.*)"$') { return $Matches[1].Replace('\"', '"').Replace('\\', '\') }
            if ($v -match "^'(.*)'$") { return $Matches[1] }
            return $v
        }
    }
    return ''
}

function Set-ModelApiKey {
    param([string]$Text, [string]$BaseUrlPart, [string]$ApiKey)
    $lines = New-Object System.Collections.Generic.List[string]
    foreach ($l in ($Text -split "`r?`n")) { $lines.Add($l) }
    $blockStarts = @()
    for ($i = 0; $i -lt $lines.Count; $i++) {
        if ($lines[$i] -match '^\s*\[\[models\]\]\s*$') { $blockStarts += $i }
    }
    if ($blockStarts.Count -eq 0) { return $Text }
    for ($b = 0; $b -lt $blockStarts.Count; $b++) {
        $start = $blockStarts[$b]
        $end = if ($b + 1 -lt $blockStarts.Count) { $blockStarts[$b + 1] - 1 } else { $lines.Count - 1 }
        $isTarget = $false
        for ($i = $start; $i -le $end; $i++) {
            if ($lines[$i] -match '^\s*base_url\s*=' -and $lines[$i] -like "*$BaseUrlPart*") { $isTarget = $true; break }
        }
        if (-not $isTarget) { continue }
        $newKeyLine = 'api_key = ' + (ConvertTo-TomlString $ApiKey)
        $found = $false
        for ($i = $start; $i -le $end; $i++) {
            if ($lines[$i] -match '^\s*api_key\s*=') { $lines[$i] = $newKeyLine; $found = $true; break }
        }
        if (-not $found) { $lines.Insert($end + 1, $newKeyLine) }
        break
    }
    return ($lines -join "`r`n")
}

function Read-Option {
    param([string]$Prompt, [string]$Default = '')
    $suffix = if ($Default) { " [$Default]" } else { '' }
    $ans = Read-Host ($Prompt + $suffix)
    if ([string]::IsNullOrWhiteSpace($ans)) { return $Default }
    return $ans.Trim()
}

function Read-Secret {
    param([string]$Prompt)
    $sec = Read-Host -Prompt $Prompt -AsSecureString
    if ($null -eq $sec -or $sec.Length -eq 0) { return '' }
    $bstr = [Runtime.InteropServices.Marshal]::SecureStringToBSTR($sec)
    try {
        $plain = [Runtime.InteropServices.Marshal]::PtrToStringBSTR($bstr)
    } finally {
        [Runtime.InteropServices.Marshal]::ZeroFreeBSTR($bstr)
    }
    if ($null -eq $plain) { return '' }
    return $plain.Trim()
}

function Select-AudioDevice {
    param(
        [string]$Title,
        [object[]]$Devices,
        [string]$CurrentValue,
        [int]$DefaultNumber,
        [string]$ZeroLabel
    )
    Write-Host ''
    Write-Host $Title -ForegroundColor White
    Write-Host ("  [0] " + $ZeroLabel)
    for ($i = 0; $i -lt $Devices.Count; $i++) {
        Write-Host ("  [{0}] {1}" -f ($i + 1), $Devices[$i].Name)
    }
    $default = $DefaultNumber
    $Devices = @($Devices)
    if ($CurrentValue) {
        $idx = -1
        for ($i = 0; $i -lt $Devices.Count; $i++) {
            if ($Devices[$i].Name -eq $CurrentValue) { $idx = $i + 1; break }
        }
        if ($idx -gt 0) { $default = $idx }
    }
    $ans = Read-Host ("Выбор [{0}]" -f $default)
    if ([string]::IsNullOrWhiteSpace($ans)) { $ans = "$default" }
    $num = 0
    if (-not [int]::TryParse($ans, [ref]$num) -or $num -lt 0 -or $num -gt $Devices.Count) {
        Write-Log "Некорректный выбор '$ans' — используем вариант по умолчанию ($default)." 'WARN'
        $num = $default
    }
    if ($num -eq 0) { return '' }
    return $Devices[$num - 1].Name
}

# ---------------------------------------------------------------------------
# VB-Cable
# ---------------------------------------------------------------------------

function Get-VbCableState {
    $render = @(Get-AudioEndpoints -Flow Render)
    $capture = @(Get-AudioEndpoints -Flow Capture)
    $hasInput = @($render | Where-Object { $_.Name -match 'CABLE Input' }).Count -gt 0
    $hasOutput = @($capture | Where-Object { $_.Name -match 'CABLE Output' }).Count -gt 0
    $cableOutputAsRender = @($render | Where-Object { $_.Name -match 'CABLE Output' }).Count
    return [pscustomobject]@{
        HasInput = $hasInput
        HasOutput = $hasOutput
        Duplicates = $cableOutputAsRender
        Render = $render
        Capture = $capture
    }
}

function Install-VbCable {
    param([object]$PayloadPaths)
    Write-Section 'VB-Audio Virtual Cable'
    $state = Get-VbCableState
    if ($state.HasInput -and $state.HasOutput) {
        Write-Log 'VB-Cable уже установлен (CABLE Input и CABLE Output найдены).' 'OK'
        if ($state.Duplicates -gt 1) {
            Write-Log ("В системе несколько endpoint'ов 'CABLE Output' в списке воспроизведения — это может быть дубль/фантом от переустановок. В VoiceBridge выбирайте именно 'CABLE Input (VB-Audio Virtual Cable)'.") 'WARN'
        }
        return $true
    }
    if ($SkipDriver) {
        Write-Log 'VB-Cable не обнаружен, но указан -SkipDriver — пропускаем установку.' 'WARN'
        return $false
    }
    if ($DryRun) {
        Write-Log '[DryRun] VB-Cable не найден; установили бы официальный драйвер (потребуется UAC).'
        return $true
    }

    $setupDir = Join-Path $env:TEMP 'VoiceBridgeSetup'
    $zip = Join-Path $setupDir 'VBCABLE_Driver_Pack45.zip'
    $url = 'https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack45.zip'
    if (-not (Download-File -Url $url -Destination $zip -Title 'VB-Cable')) {
        Write-Log 'Не удалось скачать VB-Cable. Скачайте вручную: https://vb-audio.com/Cable/ и установите, затем запустите скрипт повторно.' 'ERROR'
        return $false
    }
    try { Unblock-File -LiteralPath $zip -ErrorAction SilentlyContinue } catch { }
    $extract = Join-Path $setupDir 'extracted'
    if (Test-Path $extract) { Remove-Item $extract -Recurse -Force -ErrorAction SilentlyContinue }
    Expand-Archive -LiteralPath $zip -DestinationPath $extract -Force
    $setupExe = Get-ChildItem $extract -Recurse -Filter 'VBCABLE_Setup_x64.exe' -ErrorAction SilentlyContinue | Select-Object -First 1
    if (-not $setupExe) {
        Write-Log 'В архиве VB-Cable не найден VBCABLE_Setup_x64.exe.' 'ERROR'
        return $false
    }
    try { Unblock-File -LiteralPath $setupExe.FullName -ErrorAction SilentlyContinue } catch { }
    Write-Host ''
    Write-Host 'Сейчас откроется запрос UAC — разрешите установку драйвера VB-Cable.' -ForegroundColor Yellow
    $proc = $null
    try {
        $proc = Start-Process -FilePath $setupExe.FullName -ArgumentList '-i', '-h' -Verb RunAs -Wait -PassThru -ErrorAction Stop
    } catch {
        Write-Log ("Установка VB-Cable отменена или не запустилась (UAC/ошибка): " + $_.Exception.Message) 'WARN'
        return $false
    }
    Write-Log ("VB-Cable Setup завершился с кодом " + $proc.ExitCode)
    Start-Sleep -Seconds 2
    $state2 = Get-VbCableState
    if ($state2.HasInput -and $state2.HasOutput) {
        Write-Log 'VB-Cable установлен и устройства CABLE Input / CABLE Output появились.' 'OK'
        return $true
    }
    Write-Log 'После установки устройства CABLE пока не видны — вероятно, нужна перезагрузка Windows. После перезагрузки запустите скрипт ещё раз (он пропустит уже установленный драйвер).' 'WARN'
    return $false
}

# ---------------------------------------------------------------------------
# Kokoro TTS
# ---------------------------------------------------------------------------

$script:KokoroModels = @(
    [pscustomobject]@{ File = 'kokoro-v1.0.onnx';      Size = 325532387; Title = 'FP32 (310 МБ)';  Note = 'рекомендуется: лучшее качество, синтез ~0.9-1.0 с на фразу (i7)' }
    [pscustomobject]@{ File = 'kokoro-v1.0.fp16.onnx'; Size = 177464787; Title = 'FP16 (169 МБ)';  Note = 'меньше размер и RAM, синтез ~1.3-1.6 с на фразу' }
    [pscustomobject]@{ File = 'kokoro-v1.0.int8.onnx'; Size = 92361271;  Title = 'INT8 (88 МБ)';   Note = 'самый компактный, но на CPU медленно (7-12 с на фразу), не рекомендуется' }
)
$script:VoicesFile = [pscustomobject]@{ File = 'voices-v1.0.bin'; Size = 28214398; Title = 'голоса (27 МБ)'; Note = '54 голоса Kokoro (обязателен для работы)' }
$script:ModelBaseUrl = 'https://github.com/thewh1teagle/kokoro-onnx/releases/download/model-files-v1.0/'
# Русский голос kokoro-ru (dima) для кнопки «Озвучка» в окне субтитров.
$script:RuModelBaseUrl = 'https://huggingface.co/zaakirio/kokoro-ru/resolve/main/'
$script:RuModelFiles = @(
    [pscustomobject]@{ Url = 'onnx/model_dima_quantized.onnx'; File = 'model_dima_quantized.onnx'; Size = 138285044; Title = 'kokoro-ru dima (q8, 132 МБ)' }
    [pscustomobject]@{ Url = 'voices/dima.bin'; File = 'dima.bin'; Size = 522240; Title = 'голос dima (0.5 МБ)' }
)

function Install-Kokoro {
    param([object]$PayloadPaths, [string]$PythonExe)
    Write-Section 'Kokoro TTS (локальный сервер)'
    if ($SkipKokoro) {
        Write-Log 'Установка Kokoro пропущена (-SkipKokoro).' 'WARN'
        return $false
    }
    if (-not (Test-Path $KokoroDir)) {
        if ($DryRun) { Write-Log ("[DryRun] создали бы папку $KokoroDir") }
        else { New-Item -ItemType Directory -Path $KokoroDir -Force | Out-Null }
    }

    $files = @('server.py', 'requirements.txt', 'start_kokoro.bat', 'stop_kokoro.bat')
    foreach ($f in $files) {
        $src = Join-Path $PayloadPaths.Kokoro $f
        $dst = Join-Path $KokoroDir $f
        if ($DryRun) { Write-Log ("[DryRun] копия $f -> $dst") }
        else {
            if (-not (Test-Path $src)) { Write-Log "В payload нет $f" 'ERROR'; return $false }
            Copy-Item -LiteralPath $src -Destination $dst -Force
        }
    }
    # Русский G2P для kokoro-ru: ru_g2p.py, конфиг словаря и acute-aware espeak-data.
    $ruSrc = Join-Path $PayloadPaths.Kokoro 'ru'
    $ruDst = Join-Path $KokoroDir 'ru'
    if ($DryRun) { Write-Log ("[DryRun] копия каталога ru -> $ruDst") }
    elseif (Test-Path $ruSrc) {
        if (-not (Test-Path $ruDst)) { New-Item -ItemType Directory -Path $ruDst -Force | Out-Null }
        Copy-Item -Path (Join-Path $ruSrc '*') -Destination $ruDst -Recurse -Force
    } else {
        Write-Log 'В payload нет каталога ru (русские голоса kokoro-ru недоступны)' 'WARN'
    }
    Write-Log "Файлы сервера разложены в $KokoroDir"

    $venvDir = Join-Path $KokoroDir 'venv'
    $venvPy = Join-Path $venvDir 'Scripts\python.exe'
    if (-not (Test-Path $venvPy)) {
        if ($DryRun) {
            Write-Log ("[DryRun] создали бы venv: $PythonExe -m venv $venvDir")
        } else {
            Write-Log "Создание venv ($PythonExe -m venv $venvDir) ..."
            & $PythonExe -m venv $venvDir 2>&1 | ForEach-Object { Write-Host $_ }
            if ($LASTEXITCODE -ne 0 -or -not (Test-Path $venvPy)) {
                Write-Log 'Не удалось создать venv. Проверьте установку Python (нужен модуль venv).' 'ERROR'
                return $false
            }
        }
    } else {
        Write-Log 'venv уже существует — используем его.'
    }

    if ($DryRun) {
        Write-Log ("[DryRun] выполнили бы: `"$venvPy`" -m pip install -r `"$(Join-Path $KokoroDir 'requirements.txt')`"")
        Write-Log '[DryRun] спросили бы какие модели Kokoro ставить (1=FP32 310МБ, 2=FP16 169МБ, 3=INT8 88МБ, 4=все три; голоса 27МБ всегда) и скачали бы их в models\.'
        Write-Log '[DryRun] скачали бы русскую модель kokoro-ru dima (132 МБ) и голос dima.bin (0.5 МБ) в models\ru\.'
        Write-Log '[DryRun] запустили бы smoke-тест Kokoro (health + синтез тестовой фразы).'
        return $true
    }

    Write-Log 'Установка Python-зависимостей (pip install -r requirements.txt) ...'
    & $venvPy -m pip install --disable-pip-version-check --no-input -r (Join-Path $KokoroDir 'requirements.txt') 2>&1 | ForEach-Object { Write-Host $_ }
    if ($LASTEXITCODE -ne 0) {
        Write-Log 'pip install завершился с ошибкой. Проверьте интернет/прокси и версию Python (нужен 3.11+, рекомендуется 3.14).' 'ERROR'
        return $false
    }
    Write-Log 'Python-зависимости установлены.' 'OK'

    # Выбор моделей
    $modelsDir = Join-Path $KokoroDir 'models'
    if (-not (Test-Path $modelsDir)) { New-Item -ItemType Directory -Path $modelsDir -Force | Out-Null }

    Write-Host ''
    Write-Host 'Какие модели Kokoro установить?' -ForegroundColor White
    Write-Host '  [1] kokoro-v1.0.onnx      (FP32, 310 МБ) — рекомендуется: лучшее качество, синтез ~0.9-1.0 с на фразу'
    Write-Host '  [2] kokoro-v1.0.fp16.onnx (FP16, 169 МБ) — меньше размер и RAM, синтез ~1.3-1.6 с на фразу'
    Write-Host '  [3] kokoro-v1.0.int8.onnx (INT8,  88 МБ) — самый компактный, но на CPU медленно (7-12 с), не рекомендуется'
    Write-Host '  [4] все три модели'
    Write-Host '  Голоса voices-v1.0.bin (27 МБ) — обязательны, скачиваются всегда.'
    $choice = Read-Option -Prompt 'Выбор' -Default '1'
    $toInstall = @()
    switch ($choice) {
        '1' { $toInstall = @($script:KokoroModels[0]) }
        '2' { $toInstall = @($script:KokoroModels[1]) }
        '3' { $toInstall = @($script:KokoroModels[2]) }
        '4' { $toInstall = @($script:KokoroModels[0], $script:KokoroModels[1], $script:KokoroModels[2]) }
        default {
            Write-Log "Неизвестный выбор '$choice' — ставим FP32 (вариант 1)." 'WARN'
            $toInstall = @($script:KokoroModels[0])
        }
    }
    $toInstall += $script:VoicesFile

    $modelsOk = $true
    foreach ($m in $toInstall) {
        $dest = Join-Path $modelsDir $m.File
        if (-not (Download-File -Url ($script:ModelBaseUrl + $m.File) -Destination $dest -ExpectedSize $m.Size -Title $m.Title)) {
            $modelsOk = $false
        }
    }
    if (-not $modelsOk) {
        Write-Log 'Не все модели Kokoro скачаны. Сервер может не запуститься, пока модель/голоса не будут на месте.' 'ERROR'
        return $false
    }

    # Русская модель kokoro-ru (голос dima) — для кнопки «Озвучка» субтитров.
    $ruModelsDir = Join-Path $modelsDir 'ru'
    foreach ($m in $script:RuModelFiles) {
        $dest = Join-Path $ruModelsDir $m.File
        if (-not (Download-File -Url ($script:RuModelBaseUrl + $m.Url) -Destination $dest -ExpectedSize $m.Size -Title $m.Title)) {
            Write-Log ("Не удалось скачать русскую модель $($m.File) — озвучка субтитров работать не будет, остальное приложение работает.") 'WARN'
        }
    }

    # Smoke-тест: запускаем сервер (если порт свободен), проверяем /health и синтез, затем останавливаем.
    Write-Log 'Smoke-тест Kokoro-сервера (запуск, /health, синтез короткой фразы) ...'
    $portBusy = Test-PortOpen -Port 8880
    $started = $null
    if (-not $portBusy) {
        $started = Start-Process -FilePath $venvPy -ArgumentList 'server.py' -WorkingDirectory $KokoroDir -PassThru -WindowStyle Hidden
    }
    $healthy = $false
    $deadline = (Get-Date).AddSeconds(45)
    while ((Get-Date) -lt $deadline) {
        if (Test-PortOpen -Port 8880 -TimeoutMs 300) {
            try {
                $r = Invoke-WebRequest -Uri 'http://127.0.0.1:8880/health' -UseBasicParsing -TimeoutSec 2
                if ($r.StatusCode -eq 200) { $healthy = $true; break }
            } catch { }
        }
        Start-Sleep -Milliseconds 500
    }
    $smokeOk = $false
    if ($healthy) {
        try {
            $tmpMp3 = Join-Path $env:TEMP 'voicebridge_kokoro_smoke.mp3'
            $body = @{
                model = 'kokoro'; input = 'Hello! VoiceBridge Kokoro smoke test.'
                voice = 'bf_emma'; response_format = 'mp3'; speed = 1.0
            } | ConvertTo-Json -Compress
            Invoke-WebRequest -Uri 'http://127.0.0.1:8880/v1/audio/speech' -Method Post `
                -ContentType 'application/json; charset=utf-8' -Body ([Text.Encoding]::UTF8.GetBytes($body)) `
                -OutFile $tmpMp3 -UseBasicParsing -TimeoutSec 90 | Out-Null
            if ((Test-Path $tmpMp3) -and (Get-Item $tmpMp3).Length -gt 1000) { $smokeOk = $true }
            Remove-Item $tmpMp3 -Force -ErrorAction SilentlyContinue
        } catch {
            Write-Log ("Синтез не прошёл: " + $_.Exception.Message) 'WARN'
        }
        try {
            $ruMp3 = Join-Path $env:TEMP 'voicebridge_kokoro_ru_smoke.mp3'
            $ruBody = @{
                model = 'kokoro-ru'; input = 'Привет! Проверка русского голоса.'
                voice = 'dima'; response_format = 'mp3'; speed = 1.0
            } | ConvertTo-Json -Compress
            Invoke-WebRequest -Uri 'http://127.0.0.1:8880/v1/audio/speech' -Method Post `
                -ContentType 'application/json; charset=utf-8' -Body ([Text.Encoding]::UTF8.GetBytes($ruBody)) `
                -OutFile $ruMp3 -UseBasicParsing -TimeoutSec 120 | Out-Null
            if ((Test-Path $ruMp3) -and (Get-Item $ruMp3).Length -gt 1000) { Write-Log 'Русский голос kokoro-ru (dima) работает.' 'OK' }
            else { Write-Log 'Русский синтез вернул пустой файл.' 'WARN' }
            Remove-Item $ruMp3 -Force -ErrorAction SilentlyContinue
        } catch {
            Write-Log ("Русский синтез не прошёл: " + $_.Exception.Message) 'WARN'
        }
    }
    if ($started) {
        & taskkill.exe /PID $started.Id /T /F 2>$null | Out-Null
        Start-Sleep -Milliseconds 800
        # на случай, если venv-launcher успел отцепить дочерний процесс
        $left = Get-CimInstance Win32_Process -ErrorAction SilentlyContinue | Where-Object { $_.Name -eq 'python.exe' -and $_.CommandLine -match 'server\.py' -and $_.ExecutablePath -like "$KokoroDir*" }
        foreach ($p in $left) { try { Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue } catch { } }
    }
    if ($healthy -and $smokeOk) {
        Write-Log 'Kokoro работает: /health отвечает, тестовая фраза синтезирована в mp3.' 'OK'
        return $true
    }
    if ($portBusy -and $healthy) {
        Write-Log 'Порт 8880 уже занят другим сервером: /health отвечает, но синтез не проверен (чужой сервер не трогаем).' 'WARN'
        return $true
    }
    Write-Log 'Kokoro не прошёл smoke-тест. Запустите start_kokoro.bat вручную и посмотрите ошибку; VoiceBridge сможет работать на Edge/Google TTS.' 'ERROR'
    return $false
}

# ---------------------------------------------------------------------------
# Настройка config.toml
# ---------------------------------------------------------------------------

function Configure-VoiceBridge {
    param([object]$PayloadPaths, [string]$PythonExe, [bool]$KokoroInstalled)
    Write-Section 'Настройка config.toml'
    if ($DryRun) {
        Write-Log '[DryRun] интерактивная настройка пропущена: спросили бы аудиоустройства, проверили сеть, спросили прокси и API-ключи, включили Kokoro и записали config.toml.'
        return
    }
    $cfgPath = Join-Path $InstallDir 'config.toml'
    $backup = $null
    if (-not (Test-Path $cfgPath)) {
        if ($DryRun) { Write-Log ("[DryRun] создали бы $cfgPath из шаблона") }
        else { Copy-Item -LiteralPath $PayloadPaths.ConfigTemplate -Destination $cfgPath -Force }
        $text = Get-Content -LiteralPath $PayloadPaths.ConfigTemplate -Raw -Encoding UTF8
    } else {
        $backup = $cfgPath + '.bak-' + (Get-Date -Format 'yyyyMMdd-HHmmss')
        if (-not $DryRun) {
            Copy-Item -LiteralPath $cfgPath -Destination $backup -Force
            Write-Log ("Существующий конфиг сохранён в $backup")
        }
        $text = Get-Content -LiteralPath $cfgPath -Raw -Encoding UTF8
    }

    $audio = Get-VbCableState
    $curInput = Get-SectionValue $text 'audio' 'input_device'
    $curOutput = Get-SectionValue $text 'audio' 'output_device'
    $curLoop = Get-SectionValue $text 'audio' 'loopback_device'

    Write-Host ''
    Write-Host '--- Аудиоустройства ---' -ForegroundColor Cyan
    $inputDev = Select-AudioDevice -Title 'Микрофон, с которого вы говорите (input_device):' -Devices $audio.Capture -CurrentValue $curInput -DefaultNumber 0 -ZeroLabel 'системный по умолчанию (пусто)'
    $defOut = 0
    for ($i = 0; $i -lt $audio.Render.Count; $i++) {
        if ($audio.Render[$i].Name -match 'CABLE Input') { $defOut = $i + 1; break }
    }
    $outputDev = Select-AudioDevice -Title 'Куда VoiceBridge выводит перевод (output_device) — нужен CABLE Input:' -Devices $audio.Render -CurrentValue $curOutput -DefaultNumber $defOut -ZeroLabel 'системный вывод по умолчанию (не рекомендуется)'
    $loopDev = Select-AudioDevice -Title 'Устройство для субтитров собеседника (loopback_device — ваши наушники/динамики):' -Devices $audio.Render -CurrentValue $curLoop -DefaultNumber 0 -ZeroLabel 'системный вывод по умолчанию (пусто)'

    $text = Set-SectionValue $text 'audio' 'input_device' (ConvertTo-TomlString $inputDev)
    $text = Set-SectionValue $text 'audio' 'output_device' (ConvertTo-TomlString $outputDev)
    $text = Set-SectionValue $text 'audio' 'loopback_device' (ConvertTo-TomlString $loopDev)

    Write-Host ''
    Write-Host '--- Проверка доступности сети (напрямую, без прокси) ---' -ForegroundColor Cyan
    $targets = @(
        [pscustomobject]@{ Name = 'Groq API (Whisper STT)'; Url = 'https://api.groq.com/openai/v1/models' }
        [pscustomobject]@{ Name = 'Google AI Studio (перевод)'; Url = 'https://generativelanguage.googleapis.com/v1beta/models' }
        [pscustomobject]@{ Name = 'DeepSeek API (опционально)'; Url = 'https://api.deepseek.com/v1/models' }
        [pscustomobject]@{ Name = 'Edge TTS (озвучка)'; Url = 'https://speech.platform.bing.com/' }
        [pscustomobject]@{ Name = 'Google TTS (фоллбэк)'; Url = 'https://translate.google.com/' }
    )
    $failCount = 0
    foreach ($t in $targets) {
        $res = Test-UrlReachable -Url $t.Url
        if ($res.Ok) {
            Write-Host ("  [OK]   {0,-34} HTTP {1} ({2} мс)" -f $t.Name, $res.Code, $res.Ms) -ForegroundColor Green
        } else {
            $failCount++
            Write-Host ("  [FAIL] {0,-34} {1}" -f $t.Name, $res.Error) -ForegroundColor Yellow
        }
    }

    $sysProxy = ''
    try {
        $ie = Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Internet Settings' -ErrorAction SilentlyContinue
        if ($ie -and $ie.ProxyEnable -eq 1 -and $ie.ProxyServer) {
            $ps = "$($ie.ProxyServer)"
            if ($ps -match 'https?=([^;]+)') { $ps = $Matches[1] }
            if ($ps -notmatch '^[a-z]+://') { $ps = 'http://' + $ps }
            $sysProxy = $ps
        }
    } catch { }
    $openProxies = @()
    foreach ($port in @(10809, 10808, 1080, 7890, 7891, 2080, 8889)) {
        if (Test-PortOpen -Port $port) { $openProxies += "http://127.0.0.1:$port" }
    }
    if ($sysProxy) { Write-Host ("  Системный прокси Windows: $sysProxy") -ForegroundColor Cyan }
    if ($openProxies.Count -gt 0) { Write-Host ("  Локальные прокси-порты: " + ($openProxies -join ', ')) -ForegroundColor Cyan }

    $curUseProxy = Get-TopValue $text 'use_proxy'
    $curProxy = Get-TopValue $text 'proxy'
    if ($curUseProxy -eq 'true' -and $curProxy) {
        $defUse = 'y'
    } elseif ($failCount -gt 0 -and ($sysProxy -or $openProxies.Count -gt 0)) {
        $defUse = 'y'
    } else {
        $defUse = 'n'
    }
    $suggestProxy = $curProxy
    if ($openProxies.Count -gt 0) { $suggestProxy = $openProxies[0] }
    elseif ($sysProxy) { $suggestProxy = $sysProxy }
    elseif (-not $suggestProxy) { $suggestProxy = 'http://127.0.0.1:10809' }
    Write-Host ''
    Write-Host 'Прокси нужен, если API/Edge TTS недоступны напрямую (блокировки/роутер).' -ForegroundColor Cyan
    Write-Host 'Формат: http://127.0.0.1:10809 (для Edge TTS WebSocket подходит только http://, не socks5).'
    $useProxyAns = Read-Option -Prompt 'Использовать прокси? (y/n)' -Default $defUse
    $useProxy = $useProxyAns.ToLowerInvariant().StartsWith('y')
    if ($useProxy) {
        $proxyAddr = Read-Option -Prompt 'Адрес прокси' -Default $suggestProxy
        $text = Set-TopValue $text 'use_proxy' 'true'
        $text = Set-TopValue $text 'proxy' (ConvertTo-TomlString $proxyAddr)
    } else {
        $text = Set-TopValue $text 'use_proxy' 'false'
    }

    Write-Host ''
    Write-Host '--- API-ключи (можно пропустить — Enter; потом вставите в приложении: Настройки -> Модели и сеть) ---' -ForegroundColor Cyan
    $curGroq = Get-TopValue $text 'groq_api_key'
    $groqKey = Read-Secret -Prompt ("Groq API key (Whisper STT; console.groq.com)$(if($curGroq){' [Enter — оставить текущий]'})")
    if (-not $groqKey) { $groqKey = $curGroq }
    if ($groqKey) {
        $text = Set-TopValue $text 'groq_api_key' (ConvertTo-TomlString $groqKey)
        $text = Set-ModelApiKey -Text $text -BaseUrlPart 'api.groq.com' -ApiKey $groqKey
    }
    $curGem = ''
    $mGem = [regex]::Match($text, '(?ms)\[\[models\]\].*?base_url\s*=\s*"https://generativelanguage[^\r\n]*\r?\n.*?api_key\s*=\s*"([^"]*)"')
    if ($mGem.Success) { $curGem = $mGem.Groups[1].Value }
    $gemKey = Read-Secret -Prompt ("Google AI Studio API key (перевод Gemma/Gemini; aistudio.google.com)$(if($curGem){' [Enter — оставить текущий]'})")
    if (-not $gemKey) { $gemKey = $curGem }
    if ($gemKey) {
        $text = Set-ModelApiKey -Text $text -BaseUrlPart 'generativelanguage.googleapis.com' -ApiKey $gemKey
    }
    $mDs = [regex]::Match($text, '(?ms)\[\[models\]\].*?base_url\s*=\s*"https://api\.deepseek\.com[^\r\n]*\r?\n.*?api_key\s*=\s*"([^"]*)"')
    $curDs = ''
    if ($mDs.Success) { $curDs = $mDs.Groups[1].Value }
    $dsKey = Read-Secret -Prompt ("DeepSeek API key (опционально)$(if($curDs){' [Enter — оставить текущий]'})")
    if (-not $dsKey) { $dsKey = $curDs }
    if ($dsKey) {
        $text = Set-ModelApiKey -Text $text -BaseUrlPart 'api.deepseek.com' -ApiKey $dsKey
    }

    Write-Host ''
    Write-Host '--- Kokoro TTS ---' -ForegroundColor Cyan
    if ($KokoroInstalled) {
        $useAns = Read-Option -Prompt 'Использовать локальный Kokoro TTS по умолчанию? (y/n)' -Default 'y'
        if ($useAns.ToLowerInvariant().StartsWith('y')) {
            $curVoice = Get-SectionValue $text 'tts' 'local_tts_voice'
            if (-not $curVoice) { $curVoice = 'bf_emma' }
            $voice = Read-Option -Prompt 'Голос Kokoro (bf_emma, bf_isabella, af_bella, af_heart...)' -Default $curVoice
            $venvPy = Join-Path $KokoroDir 'venv\Scripts\python.exe'
            $text = Set-SectionValue $text 'tts' 'use_local_tts' 'true'
            $text = Set-SectionValue $text 'tts' 'autostart_local_tts' 'true'
            $text = Set-SectionValue $text 'tts' 'local_tts_url' (ConvertTo-TomlString 'http://127.0.0.1:8880/v1/audio/speech')
            $text = Set-SectionValue $text 'tts' 'local_tts_voice' (ConvertTo-TomlString $voice)
            $text = Set-SectionValue $text 'tts' 'local_tts_workdir' (ConvertTo-TomlString $KokoroDir)
            $text = Set-SectionValue $text 'tts' 'local_tts_python' (ConvertTo-TomlString $venvPy)
            $text = Set-SectionValue $text 'tts' 'local_tts_args' (ConvertTo-TomlString 'server.py')
            Write-Log 'Kokoro включён: VoiceBridge будет запускать сервер при старте и останавливать при выходе.' 'OK'
        } else {
            $text = Set-SectionValue $text 'tts' 'use_local_tts' 'false'
        }
    } else {
        Write-Log 'Kokoro не установлен — в конфиге оставлен облачный TTS (Edge/Google).' 'WARN'
    }

    $outText = $text.TrimEnd() + "`r`n"
    if ($DryRun) {
        Write-Log ("[DryRun] записали бы конфиг $cfgPath (аудио: in='$inputDev', out='$outputDev', loopback='$loopDev'; use_proxy=$useProxy; ключи: groq=$([bool]$groqKey), gemini=$([bool]$gemKey), deepseek=$([bool]$dsKey)).")
        return
    }
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($cfgPath, $outText, $utf8NoBom)

    # Валидация TOML через Python (tomllib есть в Python 3.11+)
    try {
        $check = & $PythonExe -c "import sys, tomllib; tomllib.load(open(sys.argv[1], 'rb')); print('TOML_OK')" $cfgPath 2>&1
        if ("$check" -notmatch 'TOML_OK') {
            throw "Python не смог разобрать config.toml: $check"
        }
        Write-Log 'config.toml записан и проверен парсером TOML.' 'OK'
    } catch {
        Write-Log ("Ошибка валидации конфига: " + $_.Exception.Message) 'ERROR'
        if ($backup -and (Test-Path $backup)) {
            Copy-Item -LiteralPath $backup -Destination $cfgPath -Force
            Write-Log 'Восстановлен предыдущий config.toml из бэкапа.' 'WARN'
        } else {
            Copy-Item -LiteralPath $PayloadPaths.ConfigTemplate -Destination $cfgPath -Force
            Write-Log 'Восстановлен config.toml из шаблона.' 'WARN'
        }
    }
}

# ---------------------------------------------------------------------------
# Основной сценарий
# ---------------------------------------------------------------------------

function Main {
    Write-Host ''
    Write-Host '============================================================' -ForegroundColor Cyan
    Write-Host '  VoiceBridge — установщик (VoiceBridge + VB-Cable + Kokoro)' -ForegroundColor Cyan
    Write-Host '============================================================' -ForegroundColor Cyan
    Write-Log ("Лог установки: $script:LogFile")
    if ($DryRun) { Write-Log 'Режим -DryRun: только проверка и план, ничего не изменяется.' 'WARN' }

    $payload = Get-PayloadPaths

    Write-Section 'Проверка окружения'
    Write-Log ("Папка установки VoiceBridge: $InstallDir")
    Write-Log ("Папка Kokoro: $KokoroDir")
    if (-not [Environment]::Is64BitOperatingSystem) {
        throw 'Нужна 64-битная Windows.'
    }
    $isAdmin = Test-IsAdmin
    Write-Log ("Права администратора сейчас: $isAdmin (для VB-Cable UAC будет запрошен отдельно)")

    $python = Find-PythonExe
    if (-not $python) {
        Write-Log 'Python 3.11+ не найден. Установите Python (рекомендуется 3.14 x64) с https://www.python.org/downloads/ (галочка "Add python.exe to PATH") и запустите установщик снова.' 'ERROR'
        Write-Log 'Можно также поставить из Microsoft Store («Python 3.14»).' 'ERROR'
        return 1
    }
    Write-Log ("Python: $($python.Exe) (версия $($python.Version))") 'OK'
    if ($python.Version -lt [version]'3.14') {
        Write-Log 'Рекомендуется Python 3.14 — на других версиях часть зафиксированных pip-пакетов может не иметь готовых wheel-файлов.' 'WARN'
    }

    $free = (Get-PSDrive C).Free
    Write-Log ("Свободно на C: $([math]::Round($free/1GB,1)) ГБ")
    if ($free -lt 2GB) { Write-Log 'На диске C меньше 2 ГБ свободно — для моделей Kokoro может не хватить места.' 'WARN' }
    if (-not (Test-PortOpen -Port 8880 -TimeoutMs 300)) {
        Write-Log 'Порт 8880 свободен (Kokoro можно запускать и тестировать).'
    } else {
        Write-Log 'Порт 8880 уже кем-то занят — свой Kokoro не запускаем, чужой сервер не трогаем.' 'WARN'
    }

    # 1. VoiceBridge
    Write-Section 'VoiceBridge'
    if ($DryRun) {
        Write-Log ("[DryRun] скопировали бы VoiceBridge.exe и DLL в $InstallDir")
    } else {
        if (-not (Test-Path $InstallDir)) { New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null }
        foreach ($f in @('VoiceBridge.exe', 'onnxruntime.dll', 'onnxruntime_providers_shared.dll', 'libgcc_s_seh-1.dll', 'libwinpthread-1.dll')) {
            $src = Join-Path $payload.VoiceBridge $f
            if (Test-Path $src) {
                Copy-Item -LiteralPath $src -Destination (Join-Path $InstallDir $f) -Force
            } else {
                Write-Log "В payload нет $f" 'WARN'
            }
        }
        if (Test-Path $payload.Help) {
            Copy-Item -LiteralPath $payload.Help -Destination (Join-Path $InstallDir 'HELP.md') -Force
            Write-Log 'Скопирован HELP.md.'
        }
        Write-Log ("VoiceBridge разложен в $InstallDir") 'OK'
    }

    # 2. VB-Cable
    $cableOk = Install-VbCable -PayloadPaths $payload
    if (-not $cableOk) { Write-Log 'VB-Cable не подтверждён — это не блокирует остальную установку, но без него не будет виртуального микрофона CABLE Output.' 'WARN' }

    # 3. Kokoro
    $kokoroOk = Install-Kokoro -PayloadPaths $payload -PythonExe $python.Exe
    if (-not $kokoroOk -and -not $SkipKokoro) { Write-Log 'Kokoro установлен не полностью — VoiceBridge всё равно сможет работать через Edge/Google TTS.' 'WARN' }

    # 4. Конфиг
    if ($SkipConfig) {
        Write-Log 'Интерактивная настройка пропущена (-SkipConfig).'
        if (-not $DryRun -and -not (Test-Path (Join-Path $InstallDir 'config.toml'))) {
            Copy-Item -LiteralPath $payload.ConfigTemplate -Destination (Join-Path $InstallDir 'config.toml') -Force
            Write-Log 'Создан базовый config.toml из шаблона.'
        }
    } else {
        Configure-VoiceBridge -PayloadPaths $payload -PythonExe $python.Exe -KokoroInstalled ([bool]$kokoroOk)
    }

    # 5. Ярлык в меню Пуск
    if (-not $DryRun) {
        try {
            $lnkDir = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs'
            $lnkPath = Join-Path $lnkDir 'VoiceBridge.lnk'
            $ws = New-Object -ComObject WScript.Shell
            $sc = $ws.CreateShortcut($lnkPath)
            $sc.TargetPath = Join-Path $InstallDir 'VoiceBridge.exe'
            $sc.WorkingDirectory = $InstallDir
            $sc.IconLocation = Join-Path $InstallDir 'VoiceBridge.exe'
            $sc.Description = 'VoiceBridge — голосовой переводчик'
            $sc.Save()
            Write-Log "Создан ярлык: $lnkPath"
        } catch {
            Write-Log ("Не удалось создать ярлык: " + $_.Exception.Message) 'WARN'
        }
    }

    Write-Section 'Итог'
    if ($DryRun) {
        Write-Log 'DryRun завершён: окружение проверено, изменения не вносились.' 'OK'
    } else {
        Write-Log ("Установка завершена. Запуск: " + (Join-Path $InstallDir 'VoiceBridge.exe')) 'OK'
        Write-Log ("Руководство: " + (Join-Path $InstallDir 'HELP.md'))
        Write-Log ("Остановить Kokoro вручную (если запущен отдельно): " + (Join-Path $KokoroDir 'stop_kokoro.bat'))
        Write-Log 'Напомним: в Discord/Telegram/игре выберите микрофоном «CABLE Output (VB-Audio Virtual Cable)».'
    }
    return 0
}

$exitCode = 1
try {
    $exitCode = Main
} catch {
    Write-Log ("Критическая ошибка: " + $_.Exception.Message) 'ERROR'
    Write-Log ($_.ScriptStackTrace) 'ERROR'
    $exitCode = 1
}
if (-not $NoPause -and -not $DryRun) {
    Write-Host ''
    Read-Host 'Нажмите Enter для выхода' | Out-Null
}
exit $exitCode
