# Cuts files in the window on Windows and pastes them: in the window itself,
# and in Explorer, which moves them then.
#
#   scripts\clipboard\windows-test.ps1 <folder of the built programs> <folder for screenshots and logs>
#
# Explorer is asked twice: by the verb "paste" of a folder, which is what
# "Paste" in its menu comes to, and in a window of its own, with the keys
# for pasting. It moves the real pointer, presses real keys and uses the
# real clipboard: not for a computer that somebody is working at.
# Everything it indexes and writes is in a folder of its own that it makes.
param(
    [Parameter(Mandatory = $true)][string]$Programs,
    [Parameter(Mandatory = $true)][string]$Out
)
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
public static class Hand {
    [StructLayout(LayoutKind.Sequential)] public struct Point { public int X; public int Y; }
    [StructLayout(LayoutKind.Sequential)] public struct Rect { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] public static extern void mouse_event(uint flags, uint x, uint y, uint data, UIntPtr extra);
    [DllImport("user32.dll")] public static extern bool MoveWindow(IntPtr window, int x, int y, int wide, int high, bool repaint);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr window);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr window, IntPtr after, int x, int y, int wide, int high, uint how);
    [DllImport("user32.dll")] public static extern void keybd_event(byte key, byte scan, uint flags, UIntPtr extra);
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr window, ref Point point);
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr window, out Rect rect);
    [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr window);
    [DllImport("user32.dll")] public static extern int GetSystemMetrics(int which);
    public delegate bool Each(IntPtr window, IntPtr extra);
    [DllImport("user32.dll")] public static extern bool EnumWindows(Each each, IntPtr extra);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr window);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr window, out Rect rect);
    [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr window, uint message, IntPtr first, IntPtr second);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowTextW(IntPtr window, StringBuilder text, int most);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassNameW(IntPtr window, StringBuilder text, int most);
    static string TitleOf(IntPtr window) {
        StringBuilder text = new StringBuilder(260);
        GetWindowTextW(window, text, text.Capacity);
        return text.ToString();
    }
    static string ClassOf(IntPtr window) {
        StringBuilder text = new StringBuilder(260);
        GetClassNameW(window, text, text.Capacity);
        return text.ToString();
    }
    // The window of the program that people see: the one that is shown
    // and called Anything.
    public static IntPtr WindowOf(uint process) {
        IntPtr found = IntPtr.Zero;
        EnumWindows(delegate(IntPtr window, IntPtr extra) {
            uint owner;
            GetWindowThreadProcessId(window, out owner);
            if (owner == process && IsWindowVisible(window) && TitleOf(window) == "Anything") { found = window; }
            return true;
        }, IntPtr.Zero);
        return found;
    }
    // A window of Explorer that shows a folder of this name.
    public static IntPtr ExplorerOn(string folder) {
        IntPtr found = IntPtr.Zero;
        EnumWindows(delegate(IntPtr window, IntPtr extra) {
            if (IsWindowVisible(window) && ClassOf(window) == "CabinetWClass" && TitleOf(window).Contains(folder)) { found = window; }
            return true;
        }, IntPtr.Zero);
        return found;
    }
    // What the cross in the corner of a window comes to.
    public static void Close(IntPtr window) {
        PostMessageW(window, 0x0010, IntPtr.Zero, IntPtr.Zero);
    }
}
// The clipboard, as the system keeps it.
public static class Clip {
    [DllImport("user32.dll")] static extern bool OpenClipboard(IntPtr owner);
    [DllImport("user32.dll")] static extern bool CloseClipboard();
    [DllImport("user32.dll")] static extern bool EmptyClipboard();
    [DllImport("user32.dll")] static extern IntPtr GetClipboardData(uint form);
    [DllImport("user32.dll")] static extern IntPtr SetClipboardData(uint form, IntPtr data);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern uint RegisterClipboardFormatW(string name);
    [DllImport("shell32.dll", CharSet = CharSet.Unicode)] static extern uint DragQueryFileW(IntPtr drop, uint which, StringBuilder name, uint most);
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
    // The files on it (CF_HDROP), which is what Explorer pastes.
    public static string[] Files() {
        List<string> files = new List<string>();
        if (!Open()) { return null; }
        try {
            IntPtr drop = GetClipboardData(15);
            if (drop != IntPtr.Zero) {
                uint count = DragQueryFileW(drop, 0xFFFFFFFF, null, 0);
                for (uint which = 0; which < count; which++) {
                    StringBuilder name = new StringBuilder(32768);
                    DragQueryFileW(drop, which, name, (uint)name.Capacity);
                    files.Add(name.ToString());
                }
            }
        } finally { CloseClipboard(); }
        return files.ToArray();
    }
    // What is to become of them ("Preferred DropEffect"): 2 is to be
    // moved, 1 and 5 to be copied; -1 where nothing is said.
    public static int Effect() {
        uint form = RegisterClipboardFormatW("Preferred DropEffect");
        if (!Open()) { return -2; }
        try {
            IntPtr data = GetClipboardData(form);
            if (data == IntPtr.Zero) { return -1; }
            IntPtr at = GlobalLock(data);
            if (at == IntPtr.Zero) { return -1; }
            int effect = Marshal.ReadInt32(at);
            GlobalUnlock(data);
            return effect;
        } finally { CloseClipboard(); }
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
$work = Join-Path $base ("anything-clipboard-" + [Guid]::NewGuid().ToString("N").Substring(0, 8))
$files = Join-Path $work "files"
$from = Join-Path $files "from"
$elsewhere = Join-Path $files "elsewhere"
$shelf = Join-Path $files "shelfhere"
$data = Join-Path $work "data"
New-Item -ItemType Directory -Force $work | Out-Null
$script:failures = 0
$anything = Join-Path $Programs "anything.exe"
$all = "cutme-one.txt cutme-three.txt cutme-two.txt"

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
function Click($x, $y) {
    Move-To $x $y; Start-Sleep -Milliseconds 200
    [Hand]::mouse_event(0x0002, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 80
    [Hand]::mouse_event(0x0004, 0, 0, 0, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 400
}
# Key <codes of keys>: all pressed in turn, then let go of the other way round.
function Key([byte[]]$keys) {
    foreach ($key in $keys) { [Hand]::keybd_event($key, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 40 }
    [Array]::Reverse($keys)
    foreach ($key in $keys) { [Hand]::keybd_event($key, 0, 2, [UIntPtr]::Zero); Start-Sleep -Milliseconds 40 }
    Start-Sleep -Milliseconds 400
}
$keyEscape = 0x1B; $keyControl = 0x11; $keyDown = 0x28
$keyA = 0x41; $keyC = 0x43; $keyF = 0x46; $keyV = 0x56; $keyX = 0x58; $keyZ = 0x5A
# Small letters, typed one after the other.
function Write-Keys([string]$text) {
    foreach ($letter in $text.ToUpper().ToCharArray()) { Key @([byte][char]$letter) }
}

function In-Folder($folder) { @(Get-ChildItem $folder -ErrorAction SilentlyContinue | ForEach-Object Name | Sort-Object) -join " " }
function Moved-To($folder) { ((In-Folder $folder) -eq $all) -and ((In-Folder $from) -eq "") }
function Copied-To($folder) { ((In-Folder $folder) -eq $all) -and ((In-Folder $from) -eq $all) }
function Untouched { ((In-Folder $from) -eq $all) -and ((In-Folder $elsewhere) -eq "") -and ((In-Folder $shelf) -eq "") }
function Where-They-Are {
    Write-Host "   from: $(In-Folder $from)"
    Write-Host "   elsewhere: $(In-Folder $elsewhere)"
    Write-Host "   shelfhere: $(In-Folder $shelf)"
}
# The files on the clipboard, as names in a line; and whether there are none.
function On-Clipboard { @([Clip]::Files() | ForEach-Object { Split-Path -Leaf $_ } | Sort-Object) -join " " }
function No-Files { @([Clip]::Files()).Count -eq 0 }

$script:program = $null
$script:number = 0
function Running {
    if (-not $script:program) { return $false }
    $script:program.Refresh()
    return (-not $script:program.HasExited)
}
function Quit {
    if (Running) {
        Start-Process $anything -Wait -NoNewWindow -ArgumentList @("--data-dir", "`"$data`"", "--quit")
        if (-not $script:program.WaitForExit(15000)) {
            Stop-Process -Id $script:program.Id -Force -ErrorAction SilentlyContinue
        }
    }
    $script:program = $null
}
# Again: three files where they are cut, two empty folders, an index of
# them, and the window with the three files listed. (The program is started
# anew each time: Explorer moves files behind its back, and what it knows
# of them afterwards is not what is tested here.)
function Again {
    Quit
    Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $files, $data
    New-Item -ItemType Directory -Force $from, $elsewhere, $shelf | Out-Null
    foreach ($name in "one", "two", "three") { Set-Content (Join-Path $from "cutme-$name.txt") "cut and pasted, $name" }
    & (Join-Path $Programs "anything-cli.exe") --data-dir $data index $files | Out-Null
    if ($LASTEXITCODE -ne 0) { Check "the files are indexed" $false }
    # Closing the window is to keep the program running. (Written without
    # a mark in front of it, which the program would not read past.)
    [IO.File]::WriteAllText((Join-Path $data "background.json"),
        '{"keep_running":true,"asked_about_closing":true,"hotkey":""}')
    $script:number++
    $script:program = Start-Process $anything -PassThru -ArgumentList @("--data-dir", "`"$data`"", "cutme") `
        -RedirectStandardError (Join-Path $Out "clipboard-program-$($script:number).txt")
    $null = $script:program.Handle
    $id = $script:program.Id
    if (-not (Within 60 { [Hand]::WindowOf($id) -ne [IntPtr]::Zero })) {
        Check "the window comes up" $false
        Shot "clipboard-no-window-$($script:number)"
        return $false
    }
    Start-Sleep -Seconds 3
    $script:window = [Hand]::WindowOf($id)
    [void][Hand]::MoveWindow($script:window, 0, 0, [Math]::Min(600, $wide - 420), [Math]::Min(600, $high - 60), $true)
    # Above every other window, whoever is in front: the hand has to reach it.
    [void][Hand]::SetWindowPos($script:window, [IntPtr](-1), 0, 0, 0, 0, 3)
    [void][Hand]::SetForegroundWindow($script:window)
    Start-Sleep -Seconds 1
    $corner = New-Object Hand+Point
    [void][Hand]::ClientToScreen($script:window, [ref]$corner)
    $inside = New-Object Hand+Rect
    [void][Hand]::GetClientRect($script:window, [ref]$inside)
    $scale = [Hand]::GetDpiForWindow($script:window) / 96.0
    # The first line of the list, and where the window of Explorer goes.
    $script:rowX = $corner.X + [int](120 * $scale)
    $script:rowY = $corner.Y + [int](113 * $scale)
    $script:besideX = $corner.X + $inside.Right + 12
    return $true
}
# All three files, chosen in the list.
function Choose {
    Click $script:rowX $script:rowY
    Key @($keyControl, $keyA)
}
function Cut {
    Choose
    Key @($keyControl, $keyX)
    Start-Sleep -Seconds 1
}
# Into the folder "shelfhere", in the window: it is looked for, chosen, and
# pasted into.
function Paste-On-Shelf {
    Key @($keyControl, $keyF)
    Write-Keys "shelfhere"
    Start-Sleep -Milliseconds 1500
    Key @($keyDown)
    Key @($keyControl, $keyV)
}
# What "Paste" in the menu of a folder in Explorer comes to.
$shell = New-Object -ComObject Shell.Application
function Paste-By-Verb($folder) {
    $shell.NameSpace($folder).Self.InvokeVerb("paste")
}
# A window of Explorer on the folder, a click into it, the keys for pasting.
function Paste-In-Explorer($folder, $picture) {
    $name = Split-Path -Leaf $folder
    Start-Process explorer.exe -ArgumentList "`"$folder`""
    if (-not (Within 40 { [Hand]::ExplorerOn($name) -ne [IntPtr]::Zero })) {
        Check "a window of Explorer comes up" $false
        Shot "$picture-none"
        return $false
    }
    Start-Sleep -Seconds 3
    $its = [Hand]::ExplorerOn($name)
    [void][Hand]::MoveWindow($its, $script:besideX, 0, $wide - $script:besideX, [Math]::Min(600, $high - 60), $true)
    [void][Hand]::SetWindowPos($its, [IntPtr](-1), 0, 0, 0, 0, 3)
    Start-Sleep -Seconds 1
    $place = New-Object Hand+Rect
    [void][Hand]::GetWindowRect($its, [ref]$place)
    Write-Host "   Explorer: $($place.Right - $place.Left)x$($place.Bottom - $place.Top) at $($place.Left),$($place.Top)"
    # Into the folder, which is empty there.
    Click ($place.Right - 70) ($place.Bottom - 140)
    Start-Sleep -Milliseconds 600
    Write-Host "   Explorer is in front: $([Hand]::GetForegroundWindow() -eq $its)"
    Key @($keyControl, $keyV)
    Start-Sleep -Seconds 2
    Shot $picture
    return $true
}
function Close-Explorer($folder) {
    $its = [Hand]::ExplorerOn((Split-Path -Leaf $folder))
    if ($its -ne [IntPtr]::Zero) { [Hand]::Close($its) }
    Start-Sleep -Seconds 1
}

Write-Host "the screen: ${wide}x${high}"

Say "What is on the clipboard when files are cut"
if (Again) {
    Cut
    Shot "clipboard-1-cut"
    Check "the files, as files ($(On-Clipboard))" ((On-Clipboard) -eq $all)
    Check "which are to be moved (it says $([Clip]::Effect()))" ([Clip]::Effect() -eq 2)
    $paths = @("one", "three", "two" | ForEach-Object { Join-Path $from "cutme-$_.txt" }) -join "`n"
    $text = @("$([Clip]::Text())" -split "`n" | Sort-Object) -join "`n"
    Check "their paths as text" ($text -eq $paths)
}

Say "Cut here, pasted by Explorer's verb for it"
if (Again) {
    Cut
    Check "the clipboard says that they are to be moved" ([Clip]::Effect() -eq 2)
    Paste-By-Verb $elsewhere
    $so = Within 20 { Moved-To $elsewhere }
    Where-They-Are
    Check "Explorer has moved the files" $so
    # The files are gone from where they were cut, and with that they are
    # no longer cut.
    Check "after that nothing is on the clipboard to be moved again" (Within 10 { No-Files })
    Shot "clipboard-2-after-verb"
}

Say "Cut here, pasted in a window of Explorer"
if (Again) {
    Cut
    Check "the clipboard says that they are to be moved" ([Clip]::Effect() -eq 2)
    if (Paste-In-Explorer $elsewhere "clipboard-3-explorer") {
        $so = Within 20 { Moved-To $elsewhere }
        Where-They-Are
        Check "Explorer has moved the files" $so
        Check "after that nothing is on the clipboard to be moved again" (Within 10 { No-Files })
    }
    Close-Explorer $elsewhere
}

Say "Cut and called off with Escape, then pasted by Explorer"
if (Again) {
    Cut
    Check "the clipboard says that they are to be moved" ([Clip]::Effect() -eq 2)
    Key @($keyEscape)
    Start-Sleep -Seconds 1
    Shot "clipboard-4-called-off"
    Check "after Escape the clipboard holds no files" (No-Files)
    Paste-By-Verb $elsewhere
    Start-Sleep -Seconds 3
    Where-They-Are
    Check "Explorer has moved nothing" (Untouched)
}

Say "Cut and pasted in the window, taken back, then pasted by Explorer"
if (Again) {
    Cut
    Paste-On-Shelf
    $so = Within 10 { Moved-To $shelf }
    Where-They-Are
    Check "the files are in the folder they were pasted into" $so
    Shot "clipboard-5-pasted-here"
    Check "after that the clipboard holds no files" (Within 5 { No-Files })
    Key @($keyControl, $keyZ)
    Check "taken back, they are where they were" (Within 10 { Untouched })
    Paste-By-Verb $elsewhere
    Start-Sleep -Seconds 3
    Where-They-Are
    Check "Explorer has moved nothing" (Untouched)
}

Say "Copied here, pasted by Explorer"
if (Again) {
    Choose
    Key @($keyControl, $keyC)
    Start-Sleep -Milliseconds 1500
    Check "the files are on the clipboard ($(On-Clipboard))" ((On-Clipboard) -eq $all)
    Check "and not to be moved (it says $([Clip]::Effect()))" ([Clip]::Effect() -ne 2)
    Paste-By-Verb $elsewhere
    $so = Within 20 { Copied-To $elsewhere }
    Where-They-Are
    Check "Explorer has copied the files" $so
}

Say "Cut, then something else is copied in another program"
if (Again) {
    Cut
    Check "another program copies a text" ([Clip]::SetText("something else"))
    Start-Sleep -Seconds 3
    Shot "clipboard-7-something-else"
    Paste-On-Shelf
    Start-Sleep -Milliseconds 2500
    Where-They-Are
    Check "pasting in the window moves nothing" (Untouched)
    Check "what was copied is still on the clipboard" ([Clip]::Text() -eq "something else")
}

Say "Cut, then the window is put away"
if (Again) {
    Cut
    Check "the clipboard says that they are to be moved" ([Clip]::Effect() -eq 2)
    [Hand]::Close($script:window)
    $id = $script:program.Id
    Check "the window goes" (Within 10 { [Hand]::WindowOf($id) -eq [IntPtr]::Zero })
    Start-Sleep -Seconds 1
    Check "the program keeps running" (Running)
    Check "the clipboard holds no files" (Within 5 { No-Files })
}

Say "Cut, then the program ends"
if (Again) {
    Cut
    Check "the clipboard says that they are to be moved" ([Clip]::Effect() -eq 2)
    $ending = $script:program
    Quit
    Check "the program has ended" ($ending.HasExited)
    # On Windows what is on the clipboard outlives the program that put
    # it there.
    Check "the clipboard holds no files" (No-Files)
    Paste-By-Verb $elsewhere
    Start-Sleep -Seconds 3
    Check "Explorer has moved nothing" (Untouched)
}

Say "The end"
Quit
$said = @(Get-ChildItem $Out -Filter "clipboard-program-*.txt" -ErrorAction SilentlyContinue |
    ForEach-Object { Select-String -Path $_.FullName -Pattern "panick" })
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
