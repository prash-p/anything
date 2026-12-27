# Pastes into the search box on Windows with the menu that a click with the
# right button of the mouse brings, and reads back what the box holds.
#
#   scripts\textmenu\windows-test.ps1 <folder of the built programs> <folder for screenshots and logs>
#
# Two letters are typed into the search box; another text is put on the
# clipboard; the box is clicked with the right button and "Paste" in the
# menu with the left. The box is then read by marking all of it and
# copying it: it has to hold the letters and the text after them.
#
# It moves the real pointer, presses real keys and uses the real clipboard:
# not for a computer that somebody is working at. Everything it indexes and
# writes is in a folder of its own that it makes.
param(
    [Parameter(Mandatory = $true)][string]$Programs,
    [Parameter(Mandatory = $true)][string]$Out
)
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
public static class Hand {
    [StructLayout(LayoutKind.Sequential)] public struct Point { public int X; public int Y; }
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] public static extern void mouse_event(uint flags, uint x, uint y, uint data, UIntPtr extra);
    [DllImport("user32.dll")] public static extern bool MoveWindow(IntPtr window, int x, int y, int wide, int high, bool repaint);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr window);
    [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr window, IntPtr after, int x, int y, int wide, int high, uint how);
    [DllImport("user32.dll")] public static extern void keybd_event(byte key, byte scan, uint flags, UIntPtr extra);
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr window, ref Point point);
    [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr window);
    [DllImport("user32.dll")] public static extern int GetSystemMetrics(int which);
    public delegate bool Each(IntPtr window, IntPtr extra);
    [DllImport("user32.dll")] public static extern bool EnumWindows(Each each, IntPtr extra);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr window);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowTextW(IntPtr window, StringBuilder text, int most);
    // The window of the program that people see: the one that is shown
    // and called Anything.
    public static IntPtr WindowOf(uint process) {
        IntPtr found = IntPtr.Zero;
        EnumWindows(delegate(IntPtr window, IntPtr extra) {
            uint owner;
            GetWindowThreadProcessId(window, out owner);
            StringBuilder title = new StringBuilder(260);
            GetWindowTextW(window, title, title.Capacity);
            if (owner == process && IsWindowVisible(window) && title.ToString() == "Anything") { found = window; }
            return true;
        }, IntPtr.Zero);
        return found;
    }
}
// The clipboard, as the system keeps it.
public static class Clip {
    [DllImport("user32.dll")] static extern bool OpenClipboard(IntPtr owner);
    [DllImport("user32.dll")] static extern bool CloseClipboard();
    [DllImport("user32.dll")] static extern bool EmptyClipboard();
    [DllImport("user32.dll")] static extern IntPtr GetClipboardData(uint form);
    [DllImport("user32.dll")] static extern IntPtr SetClipboardData(uint form, IntPtr data);
    [DllImport("kernel32.dll")] static extern IntPtr GlobalLock(IntPtr data);
    [DllImport("kernel32.dll")] static extern bool GlobalUnlock(IntPtr data);
    [DllImport("kernel32.dll")] static extern IntPtr GlobalAlloc(uint how, UIntPtr size);
    static bool Open() {
        for (int tries = 0; tries < 80; tries++) {
            if (OpenClipboard(IntPtr.Zero)) { return true; }
            Thread.Sleep(25);
        }
        return false;
    }
    // The text on it (CF_UNICODETEXT).
    public static string Text() {
        if (!Open()) { return null; }
        try {
            IntPtr data = GetClipboardData(13);
            if (data == IntPtr.Zero) { return null; }
            IntPtr at = GlobalLock(data);
            if (at == IntPtr.Zero) { return null; }
            string text = Marshal.PtrToStringUni(at);
            GlobalUnlock(data);
            return text;
        } finally { CloseClipboard(); }
    }
    // Another program copies this text.
    public static bool SetText(string text) {
        if (!Open()) { return false; }
        try {
            EmptyClipboard();
            byte[] bytes = Encoding.Unicode.GetBytes(text + "\0");
            IntPtr data = GlobalAlloc(0x0002, (UIntPtr)bytes.Length);
            IntPtr at = GlobalLock(data);
            Marshal.Copy(bytes, 0, at, bytes.Length);
            GlobalUnlock(data);
            return SetClipboardData(13, data) != IntPtr.Zero;
        } finally { CloseClipboard(); }
    }
}
"@
[void][Hand]::SetProcessDPIAware()

$Programs = (Resolve-Path $Programs).Path
New-Item -ItemType Directory -Force $Out | Out-Null
$Out = (Resolve-Path $Out).Path
$base = if ($env:RUNNER_TEMP) { $env:RUNNER_TEMP } else { [IO.Path]::GetTempPath() }
$work = Join-Path $base ("anything-textmenu-" + [Guid]::NewGuid().ToString("N").Substring(0, 8))
$files = Join-Path $work "files"
$data = Join-Path $work "data"
New-Item -ItemType Directory -Force $files | Out-Null
$script:failures = 0
$anything = Join-Path $Programs "anything.exe"
$typed = "zq"
$pasted = "pastedbymenu"

function Say($what) { Write-Host ""; Write-Host "== $what" }
function Check($what, [bool]$so) {
    if ($so) { Write-Host "ok: $what" }
    else { Write-Host "::error::not so: $what"; $script:failures++ }
}
function Shot($name) {
    try {
        $screen = [Windows.Forms.Screen]::PrimaryScreen.Bounds
        $picture = New-Object Drawing.Bitmap $screen.Width, $screen.Height
        $pen = [Drawing.Graphics]::FromImage($picture)
        $pen.CopyFromScreen($screen.Location, [Drawing.Point]::Empty, $screen.Size)
        $picture.Save((Join-Path $Out "$name.png"))
        $pen.Dispose(); $picture.Dispose()
    } catch { Write-Host "   (no screenshot ${name}: $_)" }
}
# Within <seconds> { is it so? }: asked until it is.
function Within($seconds, [scriptblock]$so) {
    foreach ($try in 1..($seconds * 4)) {
        if (& $so) { return $true }
        Start-Sleep -Milliseconds 250
    }
    return $false
}

# The hand. Places are pixels of the screen.
$wide = [Hand]::GetSystemMetrics(0)
$high = [Hand]::GetSystemMetrics(1)
function Move-To($x, $y) {
    # MOVE | ABSOLUTE: the screen is 65536 steps wide and high.
    [Hand]::mouse_event(0x8001, [uint32][Math]::Round($x * 65535 / ($wide - 1)), [uint32][Math]::Round($y * 65535 / ($high - 1)), 0, [UIntPtr]::Zero)
}
# Click <x> <y> [<with the right button>]
function Click($x, $y, [bool]$right = $false) {
    $down = if ($right) { 0x0008 } else { 0x0002 }
    $up = if ($right) { 0x0010 } else { 0x0004 }
    Move-To $x $y; Start-Sleep -Milliseconds 200
    [Hand]::mouse_event($down, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 80
    [Hand]::mouse_event($up, 0, 0, 0, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 400
}
# Key <codes of keys>: all pressed in turn, then let go of the other way round.
function Key([byte[]]$keys) {
    foreach ($key in $keys) { [Hand]::keybd_event($key, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 40 }
    [Array]::Reverse($keys)
    foreach ($key in $keys) { [Hand]::keybd_event($key, 0, 2, [UIntPtr]::Zero); Start-Sleep -Milliseconds 40 }
    Start-Sleep -Milliseconds 400
}
$keyControl = 0x11; $keyA = 0x41; $keyC = 0x43
# Small letters, typed one after the other.
function Write-Keys([string]$text) {
    foreach ($letter in $text.ToUpper().ToCharArray()) { Key @([byte][char]$letter) }
}
# What the search box holds: all of it marked and copied. The clipboard
# holds something else before, so that a copy that did not happen shows.
function Box-Holds {
    [void][Clip]::SetText("nothing was copied")
    Key @($keyControl, $keyA)
    Key @($keyControl, $keyC)
    Start-Sleep -Milliseconds 800
    return [Clip]::Text()
}

Say "The window"
Write-Host "the screen: ${wide}x${high}"
Set-Content (Join-Path $files "findme.txt") "something to find"
& (Join-Path $Programs "anything-cli.exe") --data-dir $data index $files | Out-Null
Check "the files are indexed" ($LASTEXITCODE -eq 0)
$program = Start-Process $anything -PassThru -ArgumentList @("--data-dir", "`"$data`"") `
    -RedirectStandardError (Join-Path $Out "textmenu-program.txt")
$null = $program.Handle
$id = $program.Id
if (-not (Within 60 { [Hand]::WindowOf($id) -ne [IntPtr]::Zero })) {
    Check "the window comes up" $false
    Shot "textmenu-no-window"
    Stop-Process -Id $id -Force -ErrorAction SilentlyContinue
    exit 1
}
Start-Sleep -Seconds 3
$window = [Hand]::WindowOf($id)
[void][Hand]::MoveWindow($window, 0, 0, [Math]::Min(900, $wide - 40), [Math]::Min(600, $high - 60), $true)
# Above every other window, whoever is in front: the hand has to reach it.
[void][Hand]::SetWindowPos($window, [IntPtr](-1), 0, 0, 0, 0, 3)
[void][Hand]::SetForegroundWindow($window)
Start-Sleep -Seconds 1
$corner = New-Object Hand+Point
[void][Hand]::ClientToScreen($window, [ref]$corner)
$scale = [Hand]::GetDpiForWindow($window) / 96.0
Write-Host "the inside of the window begins at $($corner.X),$($corner.Y); one point is $scale pixels"
# In the search box, to the right of what is typed into it.
$boxX = $corner.X + [int](150 * $scale)
$boxY = $corner.Y + [int](25 * $scale)
# "Paste" in the menu, which comes up at the pointer.
$pasteX = $boxX + [int](27 * $scale)
$pasteY = $boxY + [int](21 * $scale)

Say "Typing into the search box"
Click $boxX $boxY
Start-Sleep -Seconds 1
Write-Keys $typed
Start-Sleep -Milliseconds 1500
$before = Box-Holds
Write-Host "   the box holds: $before"
Check "the search box holds what was typed" ($before -eq $typed)
# The writing mark behind what was typed, and nothing marked.
Click $boxX $boxY
Start-Sleep -Milliseconds 1500

Say "Paste, in the menu of the right button"
[void][Clip]::SetText($pasted)
Check "the clipboard holds the text to paste" ([Clip]::Text() -eq $pasted)
Click $boxX $boxY $true
Start-Sleep -Milliseconds 1500
Shot "textmenu-1-menu"
Click $pasteX $pasteY
Start-Sleep -Seconds 2
Shot "textmenu-2-pasted"
$after = Box-Holds
Write-Host "   the box holds: $after"
Check "the search box holds what was typed and, after it, what was pasted" ($after -eq "$typed$pasted")

Say "The end"
Start-Process $anything -Wait -NoNewWindow -ArgumentList @("--data-dir", "`"$data`"", "--quit")
if (-not $program.WaitForExit(15000)) { Stop-Process -Id $id -Force -ErrorAction SilentlyContinue }
$said = @(Select-String -Path (Join-Path $Out "textmenu-program.txt") -Pattern "panick" -ErrorAction SilentlyContinue)
$said | Select-Object -Last 20 | ForEach-Object { Write-Host "   $($_.Line)" }
Check "the program had nothing to complain of" ($said.Count -eq 0)
Start-Sleep -Seconds 1
Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $work

Write-Host ""
if ($script:failures -gt 0) {
    Write-Host "$($script:failures) things were not as they should be"
    exit 1
}
Write-Host "everything was as it should be"
