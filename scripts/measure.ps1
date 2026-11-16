param(
    [string]$Exe = "$PSScriptRoot\..\target\release\dock-spike.exe",
    [string]$DockArgs = "",
    [int]$Seconds = 14,
    [string]$Shot = "$env:TEMP\dock-spike-shot.png",
    [int]$StripHeight = 75,
    [string]$Edge = "bottom",
    [int]$IdleMs = 6000,
    [int]$WarmupMs = 3500,
    [switch]$Kill,
    [switch]$NoShot
)

Add-Type -AssemblyName System.Drawing, System.Windows.Forms
Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class Native {
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string cls, string name);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
    // The dock's tray host shares the taskbar's class; skip the dock's windows.
    public static IntPtr ExplorerTray() {
        var h = IntPtr.Zero;
        while ((h = FindWindowEx(IntPtr.Zero, h, "Shell_TrayWnd", null)) != IntPtr.Zero) {
            uint pid; GetWindowThreadProcessId(h, out pid);
            try { if (System.Diagnostics.Process.GetProcessById((int)pid).ProcessName != "dock-spike") return h; }
            catch (ArgumentException) { }
        }
        return IntPtr.Zero;
    }
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern bool SystemParametersInfo(uint action, uint param, ref RECT rect, uint flags);
    [DllImport("shell32.dll")] public static extern UIntPtr SHAppBarMessage(uint msg, ref APPBARDATA data);
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
    [StructLayout(LayoutKind.Sequential)] public struct APPBARDATA {
        public uint cbSize; public IntPtr hWnd; public uint uCallbackMessage; public uint uEdge; public RECT rc; public IntPtr lParam;
    }
    public static string Desktop() {
        var tray = ExplorerTray();
        var d = new APPBARDATA(); d.cbSize = (uint)Marshal.SizeOf(typeof(APPBARDATA));
        var state = SHAppBarMessage(4, ref d);
        var work = new RECT(); SystemParametersInfo(0x30, 0, ref work, 0);
        return String.Format("taskbar visible={0} autohide={1} workarea={2},{3},{4},{5}",
            IsWindowVisible(tray), ((ulong)state & 1) != 0, work.Left, work.Top, work.Right, work.Bottom);
    }
}
"@
[void][Native]::SetProcessDPIAware()

function Capture([string]$path) {
    $b = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $y = if ($Edge -eq "top") { $b.Top } else { $b.Bottom - $StripHeight }
    $bmp = New-Object System.Drawing.Bitmap $b.Width, $StripHeight
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.CopyFromScreen($b.Left, $y, 0, 0, $bmp.Size)
    $bmp.Save($path, [System.Drawing.Imaging.ImageFormat]::Png)
    $g.Dispose(); $bmp.Dispose()
}

"before : $([Native]::Desktop())"
$log = "$env:TEMP\dock-spike.log"
$argList = "--run-for $Seconds $DockArgs".Trim()
$p = Start-Process -FilePath $Exe -ArgumentList $argList -RedirectStandardError $log -PassThru -WindowStyle Hidden
try {
    Start-Sleep -Milliseconds $WarmupMs
    $p.Refresh()
    if ($p.HasExited) { "dock exited early with code $($p.ExitCode)" }
    else {
        "running: $([Native]::Desktop())"
        if (-not $NoShot) { Capture $Shot }
        $cpu0 = $p.TotalProcessorTime; $t0 = Get-Date
        Start-Sleep -Milliseconds $IdleMs
        $p.Refresh()
        $cpu1 = $p.TotalProcessorTime; $t1 = Get-Date
        $pct = 100 * ($cpu1 - $cpu0).TotalMilliseconds / ($t1 - $t0).TotalMilliseconds / [Environment]::ProcessorCount
        "memory : workingset={0:N1} MB private={1:N1} MB" -f ($p.WorkingSet64 / 1MB), ($p.PrivateMemorySize64 / 1MB)
        "cpu    : {0:N4}% of all cores, {1:N0} ms of cpu time used in {2:N0} s idle ({3:N0} ms since start)" -f $pct, ($cpu1 - $cpu0).TotalMilliseconds, ($IdleMs / 1000), $cpu1.TotalMilliseconds
        Get-Process dock-spike -ErrorAction SilentlyContinue | Where-Object Id -ne $p.Id | ForEach-Object { "watchdog: workingset={0:N1} MB private={1:N1} MB" -f ($_.WorkingSet64 / 1MB), ($_.PrivateMemorySize64 / 1MB) }
        $gpu = (Get-Counter "\GPU Engine(pid_$($p.Id)_*)\Utilization Percentage" -ErrorAction SilentlyContinue).CounterSamples | Measure-Object CookedValue -Sum
        "gpu    : {0:N2}% utilisation across all engines ({1} engines seen)" -f $gpu.Sum, $gpu.Count
        if ($Kill) { Stop-Process -Id $p.Id -Force; "killed the dock on purpose"; Start-Sleep -Milliseconds 1500 }
        else { [void]$p.WaitForExit(($Seconds + 6) * 1000) }
    }
}
finally {
    if (-not $p.HasExited) { Stop-Process -Id $p.Id -Force; Start-Sleep -Milliseconds 1500 }
    Start-Sleep -Milliseconds 800
    "after  : $([Native]::Desktop())"
    $leftover = & $Exe --restore-taskbar
    "safety : $leftover"
    "--- dock log"
    if (Test-Path $log) { Get-Content $log }
}
