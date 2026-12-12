param([string]$Mode = 'uppercase')
$ErrorActionPreference = 'Stop'
if ($Mode -eq 'no-read') {
    [Console]::Write('partial output')
    exit 0
}
$text = [Console]::In.ReadToEnd()
switch ($Mode) {
    'uppercase' { [Console]::Write($text.ToUpperInvariant()) }
    'silent' { }
    'blank' { [Console]::Write(" `r`n`t") }
    'sleep' { Start-Sleep -Seconds 10 }
    'inherited-pipe' {
        [Console]::Write('partial output')
        $info = New-Object System.Diagnostics.ProcessStartInfo
        $info.FileName = (Get-Process -Id $PID).Path
        $info.Arguments = '-NoProfile -NonInteractive -Command "Start-Sleep -Seconds 10; [Console]::Write(''late output'')"'
        $info.UseShellExecute = $false
        $info.CreateNoWindow = $true
        $child = [System.Diagnostics.Process]::Start($info)
        $child.Dispose()
    }
    default { throw "Unknown formatter fixture mode" }
}
