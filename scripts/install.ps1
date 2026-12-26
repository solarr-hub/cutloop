# Install CutLoop on Windows, for you only. No admin needed.
#   irm https://raw.githubusercontent.com/solarr-hub/cutloop/main/scripts/install.ps1 | iex
#
# On Windows Server, from an admin PowerShell. It starts with the computer and sets a password:
#   & ([scriptblock]::Create((irm https://raw.githubusercontent.com/solarr-hub/cutloop/main/scripts/install.ps1))) -Server
param([switch]$Server, [switch]$NoLaunch, [int]$Port = 8420, [string]$Repo = 'solarr-hub/cutloop')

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
    if ($Server) { Stop-ScheduledTask -TaskName CutLoop -ErrorAction SilentlyContinue; Start-Sleep 2 }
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

    $shell = New-Object -ComObject WScript.Shell
    $links = foreach ($place in 'Desktop', 'Programs') { $shell.CreateShortcut((Join-Path ([Environment]::GetFolderPath($place)) 'CutLoop.lnk')) }
    # Older versions kept everything in the folder they were started from. If that's this folder, or
    # the one the icon already uses, stay with it.
    $here = (Get-Location -PSProvider FileSystem).ProviderPath
    $old = @($here) + @($links | ForEach-Object { $_.WorkingDirectory }) | Where-Object { $_ -and (Test-Path -LiteralPath "$_\data\cutloop.db") } | Select-Object -First 1
    $start = if ($old) { $old } else { $dir }
    foreach ($l in $links) { $l.TargetPath = $exe; $l.WorkingDirectory = $start; $l.Description = 'CutLoop'; $l.Save() }
    Write-Host 'Installed. CutLoop is on your desktop.'
    if ($old -and -not $saved) {
        Write-Host "  Your channels and clips are in $old, so the icon keeps using that folder."
        Write-Host "  To use it from any terminal too: setx CUTLOOP_HOME `"$old`""
    } else {
        Write-Host "  It keeps everything in: $data"
        Write-Host '  To use an older CutLoop folder instead: setx CUTLOOP_HOME "C:\that\folder"'
    }
    if (-not $NoLaunch) { Start-Process $exe -WorkingDirectory $start }
}

Install-CutLoop
