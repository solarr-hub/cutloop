# Install CutLoop on Windows, for you only. No admin needed.
#   irm https://raw.githubusercontent.com/solarr-hub/cutloop/main/scripts/install.ps1 | iex
#
# On Windows Server, from an admin PowerShell. It starts with the computer and sets a password:
#   & ([scriptblock]::Create((irm https://raw.githubusercontent.com/solarr-hub/cutloop/main/scripts/install.ps1))) -Server
param([switch]$Server, [switch]$NoLaunch, [int]$Port = 8420, [string]$Repo = 'solarr-hub/cutloop')

# CutLoop's icons in these folders, and what each one opens. WScript.Shell can't read or write names
# outside the PC's own alphabet, like a Russian name on an English Windows. This can.
function Get-CutLoopIcon([string[]]$In) {
    $shell = New-Object -ComObject Shell.Application
    foreach ($place in $In | Where-Object { $_ -and [IO.Directory]::Exists($_) }) {
        foreach ($f in Get-ChildItem -LiteralPath $place -Filter 'CutLoop*.lnk' -File) {
            try {
                $link = $shell.NameSpace([string]$place).ParseName($f.Name).GetLink
                if ([IO.Path]::GetFileName($link.Path) -like 'cutloop*.exe') {
                    [pscustomobject]@{ File = $f.FullName; Exe = $link.Path; Folder = $link.WorkingDirectory.TrimEnd('\') }
                }
            } catch { }   # a broken icon says nothing
        }
    }
}

function Set-CutLoopIcon([string]$File, [string]$Exe, [string]$Folder) {
    $new = -not [IO.File]::Exists($File)
    if ($new) { [IO.File]::WriteAllBytes($File, [byte[]]@()) }
    try {
        $link = (New-Object -ComObject Shell.Application).NameSpace([IO.Path]::GetDirectoryName($File)).ParseName([IO.Path]::GetFileName($File)).GetLink
        $link.Path = $Exe
        $link.WorkingDirectory = $Folder
        $link.Description = 'CutLoop'
        $link.Save()
    } catch {
        if ($new) { [IO.File]::Delete($File) }
        throw
    }
}

function Test-CutLoopFolder([string]$Folder) { $Folder -and [IO.File]::Exists("$Folder\data\cutloop.db") }

# Folders with an older CutLoop's things in them: these, and one folder down. Newest first.
function Find-CutLoopFolder([string[]]$In) {
    $places = @($In | Where-Object { $_ -and [IO.Directory]::Exists($_) })
    $all = $places + @($places | ForEach-Object { Get-ChildItem -LiteralPath $_ -Directory -ErrorAction SilentlyContinue } | ForEach-Object { $_.FullName })
    $all | Where-Object { Test-CutLoopFolder $_ } | ForEach-Object { $_.TrimEnd('\') } | Sort-Object -Unique |
        Sort-Object { [IO.File]::GetLastWriteTime("$_\data\cutloop.db") } -Descending
}

# The version of the CutLoop that's open on this port, or nothing.
function Get-OpenCutLoop([int]$Port) {
    try { $h = Invoke-RestMethod "http://127.0.0.1:$Port/health" -UseBasicParsing -TimeoutSec 3 } catch { return }
    if ($h.service -eq 'cutloop-rust') { if ($h.version) { "$($h.version)" } else { 'an old one' } }
}

# What this program says when it's asked its version, and how that ended. Up to 1.9.0, CutLoop set up a
# folder even for that. In a throwaway one, so the next install doesn't find an empty CutLoop and take
# it for the one in use.
function Get-CutLoopAnswer([string]$Exe) {
    $was = $env:CUTLOOP_HOME
    $temp = Join-Path ([IO.Path]::GetTempPath()) "cutloop-$([guid]::NewGuid())"
    try { $env:CUTLOOP_HOME = $temp; $said = "$(& $Exe version)"; [pscustomobject]@{ Said = $said; Code = $LASTEXITCODE } }
    finally { $env:CUTLOOP_HOME = $was; Remove-Item -LiteralPath $temp -Recurse -Force -ErrorAction SilentlyContinue }
}

function Test-CutLoopVersion([string]$Exe, [string]$Version) { (Get-CutLoopAnswer $Exe).Said -like "*CutLoop v$Version (*" }

# Why this program doesn't start on this PC, or nothing if it does.
function Get-CutLoopProblem([string]$Exe) {
    try { $a = Get-CutLoopAnswer $Exe } catch { return "Windows wouldn't start it: $($_.Exception.Message)" }
    if ($a.Code -eq -1073741515) {
        return "This PC doesn't have Microsoft's Visual C++ runtime, which CutLoop needs. Get it from https://aka.ms/vs/17/release/vc_redist.x64.exe and run this again."
    }
    if ($a.Code -ne 0 -or $a.Said -notlike '*CutLoop v*') { "It doesn't start on this PC (error $($a.Code))." }
}

function Install-CutLoop {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'   # Windows PowerShell downloads far slower with the bar on
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    if (-not [Environment]::Is64BitOperatingSystem) { throw 'CutLoop needs 64-bit Windows.' }
    if ($Server) {
        $me = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
        if (-not $me.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { throw 'Open PowerShell as administrator for -Server, then run this again.' }
    }

    $file = 'cutloop-windows-x86_64.exe'
    $from = "https://github.com/$Repo/releases/latest/download"
    $dir = Join-Path $env:LOCALAPPDATA 'Programs\CutLoop'
    $exe = Join-Path $dir 'cutloop.exe'
    $new = Join-Path $dir 'cutloop.new.exe'
    New-Item -ItemType Directory -Force $dir | Out-Null

    Write-Host 'Downloading CutLoop...'
    Invoke-WebRequest "$from/$file" -OutFile $new -UseBasicParsing
    $sums = (Invoke-WebRequest "$from/SHA256SUMS.txt" -UseBasicParsing).Content
    if ($sums -is [byte[]]) { $sums = [Text.Encoding]::UTF8.GetString($sums) }
    $line = $sums -split "`n" | Where-Object { $_ -match "^([0-9a-fA-F]{64})\s+\*?$([regex]::Escape($file))\s*$" } | Select-Object -First 1
    if (-not $line -or $line.Substring(0, 64) -ne (Get-FileHash $new -Algorithm SHA256).Hash) {
        Remove-Item $new
        throw "The download doesn't match its checksum, so I didn't install it. Try again."
    }
    # Before the one that's there now is replaced.
    if ($why = Get-CutLoopProblem $new) {
        Remove-Item $new -ErrorAction SilentlyContinue
        throw "I didn't install CutLoop. $why"
    }
    if ($Server) {
        Stop-ScheduledTask -TaskName CutLoop -ErrorAction SilentlyContinue; Start-Sleep 2
        if ($open = Get-OpenCutLoop $Port) { throw "Another CutLoop ($open) is open on port $Port. Close it, then run this again." }
    }
    try { Move-Item $new $exe -Force } catch { throw 'CutLoop is open. Close it, then run this again.' }

    # So "cutloop" works in any new terminal.
    $path = [Environment]::GetEnvironmentVariable('Path', 'User')
    if (($path -split ';') -notcontains $dir) { [Environment]::SetEnvironmentVariable('Path', (@($path, $dir) | Where-Object { $_ }) -join ';', 'User') }

    # Where CutLoop keeps its things. Only a saved CUTLOOP_HOME counts, not one typed in this window.
    $saved = [Environment]::GetEnvironmentVariable('CUTLOOP_HOME', 'User')
    if (-not $saved) { $saved = [Environment]::GetEnvironmentVariable('CUTLOOP_HOME', 'Machine') }
    $data = if ($saved) { $saved } else { Join-Path $env:LOCALAPPDATA 'CutLoop' }

    if ($Server) {
        # Letters that are easy to tell apart.
        $abc = 'abcdefghjkmnpqrstuvwxyz23456789'.ToCharArray()
        $raw = New-Object byte[] 16
        (New-Object Security.Cryptography.RNGCryptoServiceProvider).GetBytes($raw)
        $pass = -join ($raw | ForEach-Object { $abc[$_ % $abc.Length] })
        $envFile = Join-Path $data '.env'
        $hasPassword = { (Test-Path -LiteralPath $envFile) -and (Select-String -LiteralPath $envFile -Pattern '^CUTLOOP_PASSWORD_HASH=.+' -Quiet) }
        $locked = & $hasPassword
        if (-not $locked) {
            # From the folder the task starts in, so the password lands where the task will look for it.
            $was = $env:CUTLOOP_HOME
            Push-Location $dir
            try { $env:CUTLOOP_HOME = $saved; & $exe set-password $pass | Out-Null } finally { $env:CUTLOOP_HOME = $was; Pop-Location }
            if ($LASTEXITCODE -ne 0 -or -not (& $hasPassword)) { throw "I couldn't set a password, so I'm not putting this on your network." }
        }
        $act = New-ScheduledTaskAction -Execute $exe -Argument "--server --host 0.0.0.0 --port $Port" -WorkingDirectory $dir
        $who = New-ScheduledTaskPrincipal -UserId "$env:USERDOMAIN\$env:USERNAME" -LogonType S4U
        $set = New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero) -RestartCount 99 -RestartInterval (New-TimeSpan -Minutes 1) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
        Register-ScheduledTask -TaskName CutLoop -Action $act -Trigger (New-ScheduledTaskTrigger -AtStartup) -Principal $who -Settings $set -Force | Out-Null
        Start-ScheduledTask -TaskName CutLoop
        $shown = if ($locked) { 'the one you already set' } else { "$pass   (write this down)" }
        Write-Host "`nCutLoop is running, and starts with this computer."
        Write-Host "  Here:     http://127.0.0.1:$Port"
        Write-Host "  Password: $shown"
        Write-Host "  Data:     $data"
        Write-Host "`nTo open it from other computers on your network, allow the port once:"
        Write-Host "  New-NetFirewallRule -DisplayName CutLoop -Direction Inbound -Protocol TCP -LocalPort $Port -Action Allow -Profile Private,Domain"
        return
    }

    # Older versions kept everything in the folder they were started from. If that's this folder, or
    # the one the icon already uses, stay with it.
    $places = 'Programs', 'Desktop' | ForEach-Object { [Environment]::GetFolderPath($_) } | Where-Object { $_ }
    $icons = @(Get-CutLoopIcon ($places + "$env:APPDATA\Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar"))
    $here = (Get-Location -PSProvider FileSystem).ProviderPath
    $ours = $icons | Where-Object { [IO.Path]::GetFileName($_.File) -eq 'CutLoop.lnk' } | ForEach-Object { $_.Folder }
    $old = @($here) + @($ours) | Where-Object { Test-CutLoopFolder $_ } | Select-Object -First 1
    # Otherwise look in the usual places. Only one, and nothing newer in use? That's it. More than one
    # and it's not for me to guess.
    $others = @()
    if (-not $old -and -not $saved) {
        $look = @("$env:USERPROFILE\cutloop", [Environment]::GetFolderPath('MyDocuments'), [Environment]::GetFolderPath('Desktop'))
        try { $look += (New-Object -ComObject Shell.Application).NameSpace('shell:Downloads').Self.Path } catch { $look += "$env:USERPROFILE\Downloads" }
        $look += $icons | ForEach-Object { $_.Folder; [IO.Path]::GetDirectoryName($_.Exe) }
        $others = @(Find-CutLoopFolder $look | Where-Object { $_ -ne $data })
        if ($others.Count -eq 1 -and -not (Test-CutLoopFolder $data)) { $old = $others[0]; $others = @() }
    }
    $start = if ($old) { $old } else { $dir }

    try {
        foreach ($place in $places) { Set-CutLoopIcon (Join-Path $place 'CutLoop.lnk') $exe $start }
        Write-Host 'Installed. CutLoop is on your desktop.'
    } catch {
        Write-Host "Installed, but I couldn't put an icon on your desktop. Try the Start menu, or type cutloop in a new terminal."
    }
    # An older icon for the same folder would keep opening the older version.
    foreach ($i in $icons | Where-Object { $old -and $_.Folder -eq $old }) { try { Set-CutLoopIcon $i.File $exe $old } catch { } }
    if ($old -and -not $saved) {
        Write-Host "  Your channels and clips are in $old, so it keeps using that folder."
        Write-Host "  To use it from any terminal too: setx CUTLOOP_HOME `"$old`""
    } elseif ($others -and -not (Test-CutLoopFolder $data)) {
        Write-Host "`nI found more than one older CutLoop folder, so I didn't open one. Paste the line of the"
        Write-Host 'one you want here, then open CutLoop from your desktop:'
        $others | ForEach-Object {
            Write-Host "`n  Last used $([IO.File]::GetLastWriteTime("$_\data\cutloop.db").ToString('d MMMM yyyy')):"
            Write-Host "  setx CUTLOOP_HOME `"$_`""
        }
        Write-Host "`nTo start fresh instead, just open CutLoop. The older folders stay as they are."
        $NoLaunch = $true
    } else {
        Write-Host "  It keeps everything in: $data"
        if ($others) {
            Write-Host '  There are older CutLoop folders too. To use one instead:'
            $others | ForEach-Object { Write-Host "    setx CUTLOOP_HOME `"$_`"" }
        } else {
            Write-Host '  To use an older CutLoop folder instead: setx CUTLOOP_HOME "C:\that\folder"'
        }
    }

    # Opening CutLoop while another one is open only shows that other one.
    $envFile = Join-Path $(if ($saved) { $saved } elseif ($old) { $old } else { $data }) '.env'
    if ([IO.File]::Exists($envFile) -and [IO.File]::ReadAllText($envFile) -match '(?m)^\s*CUTLOOP_PORT\s*=\s*["'']?(\d+)') { $Port = $Matches[1] }
    $open = Get-OpenCutLoop $Port
    if ($open -and -not (Test-CutLoopVersion $exe $open)) {
        Write-Host "`nAnother CutLoop ($open) is still open. Close it, then open CutLoop again to get this one."
        return
    }
    if (-not $NoLaunch) { Start-Process $exe -WorkingDirectory $start }
}

Install-CutLoop
