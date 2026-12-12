#requires -Version 7.4
[CmdletBinding()]
param(
    [Parameter(Mandatory)] [string] $Exe,
    [Parameter(Mandatory)] [string] $Report,
    [Parameter(Mandatory)] [string] $Conditions,
    [ValidateRange(1, 1000)] [int] $Samples = 20,
    [ValidateRange(1, 1000)] [int] $IdleSamples = 1,
    [ValidateRange(1, 600)] [int] $SettleSeconds = 15
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (-not $IsWindows) { throw 'This measurement requires an interactive Windows desktop.' }
if ($IdleSamples -gt $Samples) { throw 'IdleSamples must be at most Samples.' }
$binary = Get-Item -LiteralPath $Exe
if ($binary -isnot [IO.FileInfo] -or $binary.Extension -ine '.exe') { throw 'Expected an executable file.' }
$reportPath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Report)

if (-not ('PinaraV2.Window' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;

namespace PinaraV2 {
    public static class Window {
        [StructLayout(LayoutKind.Sequential)]
        struct Rect { public int Left, Top, Right, Bottom; }

        [StructLayout(LayoutKind.Sequential)]
        struct MonitorInfo { public int Size; public Rect Bounds, Work; public uint Flags; }

        [DllImport("user32")] static extern uint GetWindowThreadProcessId(IntPtr window, out uint pid);
        [DllImport("user32")] static extern bool IsWindowVisible(IntPtr window);
        [DllImport("user32")] static extern bool IsWindowEnabled(IntPtr window);
        [DllImport("user32")] static extern bool IsIconic(IntPtr window);
        [DllImport("user32")] static extern bool GetClientRect(IntPtr window, out Rect rect);
        [DllImport("user32", CharSet = CharSet.Unicode)]
        static extern IntPtr SendMessageTimeout(IntPtr window, uint msg, UIntPtr w, IntPtr l,
            uint flags, uint timeout, out UIntPtr result);
        [DllImport("user32")] static extern IntPtr MonitorFromWindow(IntPtr window, uint flags);
        [DllImport("user32", CharSet = CharSet.Unicode, SetLastError = true)]
        static extern bool GetMonitorInfo(IntPtr monitor, ref MonitorInfo info);
        [DllImport("user32", SetLastError = true)]
        static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
        [DllImport("user32")] public static extern uint GetDpiForWindow(IntPtr window);
        [DllImport("kernel32")] public static extern uint GetActiveProcessorCount(ushort group);

        public static bool Ready(IntPtr window, int owner) {
            uint pid;
            Rect client;
            UIntPtr result;
            return window != IntPtr.Zero && GetWindowThreadProcessId(window, out pid) != 0 &&
                pid == owner && IsWindowVisible(window) && IsWindowEnabled(window) && !IsIconic(window) &&
                GetClientRect(window, out client) && client.Right > 0 && client.Bottom > 0 &&
                SendMessageTimeout(window, 0 /* WM_NULL */, UIntPtr.Zero, IntPtr.Zero,
                    3 /* SMTO_BLOCK | SMTO_ABORTIFHUNG */, 100, out result) != IntPtr.Zero;
        }

        public static string Resolution(IntPtr window) {
            var previous = SetThreadDpiAwarenessContext(new IntPtr(-4)); // PER_MONITOR_AWARE_V2
            if (previous == IntPtr.Zero) throw new Win32Exception();
            try {
                var info = new MonitorInfo { Size = Marshal.SizeOf<MonitorInfo>() };
                if (!GetMonitorInfo(MonitorFromWindow(window, 2), ref info)) throw new Win32Exception();
                return (info.Bounds.Right - info.Bounds.Left) + "x" + (info.Bounds.Bottom - info.Bounds.Top);
            } finally {
                SetThreadDpiAwarenessContext(previous);
            }
        }
    }
}
'@
}

function Get-Statistics ([double[]] $Values) {
    if ($Values.Length -eq 0) {
        return [ordered]@{ n = 0; median = $null; p95 = $null; max = $null }
    }
    $sorted = @($Values | Sort-Object)
    $count = $sorted.Count
    $middle = [int][Math]::Floor($count / 2)
    $median = if ($count % 2) { $sorted[$middle] } else { ($sorted[$middle - 1] + $sorted[$middle]) / 2 }
    [ordered]@{
        n = $count
        median = $median
        p95 = $sorted[[int][Math]::Ceiling(0.95 * $count) - 1]
        max = $sorted[-1]
    }
}

function Measure-Launch ($Sample, [uint32] $Processors) {
    $temp = [IO.Directory]::CreateTempSubdirectory('pinara-v2-01-')
    $process = [Diagnostics.Process]::new()
    $started = $false
    try {
        $info = $process.StartInfo
        $info.FileName = $binary.FullName
        $info.UseShellExecute = $false
        $info.CreateNoWindow = $true  # Suppress a console window, allow the application's own GUI.
        $info.WorkingDirectory = $temp.FullName
        foreach ($kind in 'CONFIG', 'STATE', 'CACHE') {
            $info.Environment["PINARA_${kind}_DIR"] = Join-Path $temp.FullName $kind
        }

        $timer = [Diagnostics.Stopwatch]::StartNew()
        $started = $process.Start()
        if (-not $started) { throw 'Executable did not start.' }
        $Sample.pid = $process.Id
        while ($true) {
            $process.Refresh()
            if ($process.HasExited) { throw "Exited before window readiness (code $($process.ExitCode))." }
            if ($timer.ElapsedMilliseconds -ge 30000) { throw 'Window readiness timed out after 30 s.' }
            $hwnd = $process.MainWindowHandle
            if ($process.MainWindowTitle -ceq 'Pinara' -and [PinaraV2.Window]::Ready($hwnd, $process.Id)) { break }
            Start-Sleep -Milliseconds 20
        }
        $Sample.startupMs = $timer.Elapsed.TotalMilliseconds
        $Sample.monitorPixels = [PinaraV2.Window]::Resolution($hwnd)
        $Sample.windowDpi = [PinaraV2.Window]::GetDpiForWindow($hwnd)

        if ($Sample.withIdleMeasurement) {
            if ($process.WaitForExit($SettleSeconds * 1000)) { throw 'Exited during settling.' }
            $process.Refresh()
            $cpuStart = $process.TotalProcessorTime
            $timer.Restart()
            if ($process.WaitForExit(60000)) { throw 'Exited during the idle CPU interval.' }
            $process.Refresh()
            $cpuDelta = $process.TotalProcessorTime - $cpuStart
            $Sample.idleSeconds = $timer.Elapsed.TotalSeconds
            $Sample.idleCpuSeconds = $cpuDelta.TotalSeconds
            $Sample.idleCpuMachinePercent = 100 * $Sample.idleCpuSeconds / ($Sample.idleSeconds * $Processors)
            $Sample.privateBytes = $process.PrivateMemorySize64

            if ($process.MainWindowHandle -ne $hwnd -or -not [PinaraV2.Window]::Ready($hwnd, $process.Id)) {
                throw 'Main window changed or stopped responding during the idle interval.'
            }
        }
        $timer.Restart()
        if (-not $process.CloseMainWindow()) { throw 'Could not request WM_CLOSE.' }
        if (-not $process.WaitForExit(10000)) { throw 'WM_CLOSE did not terminate the process within 10 s.' }
        $Sample.exitMs = $timer.Elapsed.TotalMilliseconds
        if ($process.ExitCode -ne 0) { throw "Abnormal exit code $($process.ExitCode)." }
    } finally {
        try {
            if ($started -and -not $process.HasExited) {
                $Sample.forcedCleanup = $true
                $process.Kill($true)
                if (-not $process.WaitForExit(10000)) { throw "Cleanup timed out for PID $($process.Id) in $temp." }
            }
            if ($started) { $Sample.exitCode = $process.ExitCode }
            $resolved = (Get-Item -LiteralPath $temp.FullName).FullName
            $tempRoot = [IO.Path]::TrimEndingDirectorySeparator([IO.Path]::GetFullPath([IO.Path]::GetTempPath()))
            if ([IO.Path]::GetDirectoryName($resolved) -ne $tempRoot -or $resolved -ne $temp.FullName -or
                $temp.Name -notlike 'pinara-v2-01-*' -or ($temp.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                throw "Unexpected temporary directory: $resolved"
            }
            Remove-Item -LiteralPath $resolved -Force -Recurse
        } finally {
            $process.Dispose()
        }
    }
}

$processors = [PinaraV2.Window]::GetActiveProcessorCount(0xffff)
if (-not $processors) { throw 'Cannot determine the host logical CPU count.' }
$results = [ordered]@{
    startedUtc = [datetime]::UtcNow.ToString('o')
    executable = $binary.FullName
    executableBytes = $binary.Length
    executableModifiedUtc = $binary.LastWriteTimeUtc.ToString('o')
    conditions = $Conditions
    os = [Environment]::OSVersion.VersionString
    cpu = $env:PROCESSOR_IDENTIFIER
    hostLogicalProcessors = $processors
    startupType = 'Fresh process and empty Pinara profile each time; OS file cache uncontrolled'
    stopwatchFrequencyHz = [Diagnostics.Stopwatch]::Frequency
    windowPollMs = 20
    messageTimeoutMs = 100
    settleSeconds = $SettleSeconds
    idleTargetSeconds = 60
    requested = $Samples
    successful = 0
    idleRequested = $IdleSamples
    idleSuccessful = 0
    units = [ordered]@{ startupMs = 'ms'; exitMs = 'ms'; privateBytes = 'bytes'; idleCpuMachinePercent = '% of host CPU capacity' }
    samples = [Collections.Generic.List[object]]::new()
    summary = [ordered]@{}
}
# Reserve a new report before starting the first process. Keep failed attempts in it.
$stream = [IO.File]::Open($reportPath, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::Read)
try {
    for ($i = 1; $i -le $Samples; $i++) {
        $sample = [ordered]@{
            number = $i
            withIdleMeasurement = $i -gt ($Samples - $IdleSamples)
            ok = $false
            forcedCleanup = $false
        }
        $results.samples.Add($sample)
        try {
            Measure-Launch $sample $processors
            $sample.ok = $true
            $results.successful++
            if ($sample.withIdleMeasurement) { $results.idleSuccessful++ }
        } catch {
            $sample.error = $_.Exception.Message
            throw
        }
    }
} finally {
    try {
        foreach ($metric in $results.units.Keys) {
            $values = @(foreach ($sample in $results.samples) {
                if ($sample.ok -and $sample.Contains($metric)) { $sample[$metric] }
            })
            $results.summary[$metric] = Get-Statistics $values
        }
        $json = $results | ConvertTo-Json -Depth 5
        $bytes = [Text.Encoding]::UTF8.GetBytes($json)
        $stream.Write($bytes, 0, $bytes.Length)
    } finally {
        $stream.Dispose()
    }
}
