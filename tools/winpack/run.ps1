# Runs every automatic test of the pack and writes ALL-RESULTS.txt; started by RUN-ME.bat.
# Must work with Windows PowerShell 5.1 (part of Windows 11). ASCII only: 5.1 reads a file without BOM as ANSI.
# tools/winpack/selftest.sh runs this same file on Linux with PowerShell 7.
param([int]$Limit = 60) # seconds one program may run
Set-StrictMode -Version 2
$ErrorActionPreference = 'Stop'

$win = $env:OS -eq 'Windows_NT'
$files = $PSScriptRoot
$top = [IO.Path]::GetDirectoryName($files)
$report = [IO.Path]::Combine($top, 'ALL-RESULTS.txt')
$tests = [IO.Path]::Combine($files, 'tests')
$src = [IO.Path]::Combine($files, 'src')
$work = [IO.Path]::Combine($files, 'work')
$ruster = [IO.Path]::Combine($files, 'ruster.exe')
$exe = if ($win) { '.exe' } else { '' } # what `ruster build x.rus` adds to `x`
$latin1 = [Text.Encoding]::GetEncoding(28591) # one char per byte, so strings hold program output exactly
$utf8 = New-Object Text.UTF8Encoding $false

$info = @()
$passes = @()
$fails = @()
$notes = @()
$hangs = 0
$boxCloser = $false

function Bytes([string]$text) { $latin1.GetString($utf8.GetBytes($text)) }
function ReadBytes([string]$path) {
    NeedFile $path
    $latin1.GetString([IO.File]::ReadAllBytes($path))
}
function NeedFile([string]$path) {
    if (-not [IO.File]::Exists($path)) { Blocked "$([IO.Path]::GetFileName($path)) is missing: an antivirus probably removed it" }
}

# One line of program output for the report: readable, control characters visible, not too long.
function Show([string]$line) {
    $s = $utf8.GetString($latin1.GetBytes($line))
    $s = [regex]::Replace($s, '[\x00-\x1f\x7f]', { param($m) '\x{0:X2}' -f [int]$m.Value[0] })
    if ($s.Length -gt 200) { $s = $s.Substring(0, 200) + '...' }
    $s
}

function Head([string]$name, [string]$text) {
    if ($text -eq '') { return "${name}: empty" }
    $lines = $text.Split("`n")
    $s = "${name} ($($text.Length) bytes):"
    foreach ($l in ($lines | Select-Object -First 8)) { $s += "`n    " + (Show $l) }
    $s
}

# Where two outputs start to differ, with the next lines of both.
function Compare-Output([string]$name, [string]$want, [string]$got) {
    $w = $want.Split("`n")
    $g = $got.Split("`n")
    $n = [Math]::Min($w.Length, $g.Length)
    $i = 0
    while ($i -lt $n -and [string]::Equals($w[$i], $g[$i], [StringComparison]::Ordinal)) { $i++ }
    $s = "$name is wrong from line $($i + 1) on ($($got.Length) bytes, expected $($want.Length)):"
    foreach ($side in @(@('expected', $w), @('got     ', $g))) {
        for ($k = $i; $k -lt $i + 4; $k++) {
            if ($k -eq $side[1].Length - 1 -and $side[1][$k] -eq '') { $s += "`n    $($side[0]) (end)"; break }
            if ($k -lt $side[1].Length) { $s += "`n    $($side[0]) " + (Show $side[1][$k]) }
            elseif ($k -eq $side[1].Length) { $s += "`n    $($side[0]) (end, without a line break)" }
        }
    }
    $s
}

function Explain([int]$code) {
    if ($code -ge 0 -and $code -lt 256) {
        $known = @{ 101 = 'a Ruster panic'; 102 = 'the leak check found a leak' }
        if ($known.ContainsKey($code)) { return "$code ($($known[$code]))" }
        return "$code"
    }
    $hex = '0x{0:X8}' -f $code
    $known = @{
        '0xC0000005' = 'access violation'; '0xC00000FD' = 'stack overflow'; '0xC0000135' = 'a DLL is missing'
        '0xC0000139' = 'a function is missing in a DLL'; '0xC000001D' = 'illegal instruction'; '0xC0000094' = 'division by zero'
        '0xC0000374' = 'heap corruption'; '0xC0000409' = 'stack damage or abort'; '0xC000007B' = 'not a valid program'
        '0xC0000022' = 'access denied'; '0xC0000142' = 'a DLL did not start'; '0x80000003' = 'breakpoint'
    }
    if ($known.ContainsKey($hex)) { return "$hex ($($known[$hex]))" }
    $hex
}

# A test fails by calling Fail; anything else thrown is a mistake in this script and is reported as such.
$why = $null
function Fail([string]$text) {
    $script:why = $text
    throw 'test failed'
}

function Blocked([string]$text) {
    $script:notes += 'Windows or an antivirus blocked or removed programs. What to do: see READ-ME.txt, below part 1.'
    Fail $text
}

function Stop-Tree($p) {
    $ErrorActionPreference = 'Continue'
    if ($win) { & "$env:SystemRoot\System32\taskkill.exe" /T /F /PID $p.Id *> $null }
    else { $p.Kill($true) }
    if (-not $p.WaitForExit(5000)) { try { $p.Kill() } catch { } }
}

# Runs one program to its end or to the time limit. Stdout and stderr come back byte for byte.
# -Slow waits before it reads stdout, so that the pipe fills up.
function Run([string]$path, [string]$arguments = '', [string]$dir = $work, [string]$stdin = '', [switch]$Slow) {
    NeedFile $path
    $start = New-Object Diagnostics.ProcessStartInfo
    $start.FileName = $path
    $start.Arguments = $arguments
    $start.WorkingDirectory = $dir
    $start.UseShellExecute = $false # no SmartScreen question
    $start.CreateNoWindow = $true   # a console of its own: Ruster programs change the code page of theirs
    $start.RedirectStandardInput = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    try { $p = [Diagnostics.Process]::Start($start) }
    catch {
        $e = $_.Exception.GetBaseException()
        $n = if ($e -is [ComponentModel.Win32Exception]) { $e.NativeErrorCode } else { 0 }
        $text = "$([IO.Path]::GetFileName($path)) could not be started: $($e.Message) (error $n)"
        if ($n -eq 4551) { $text += "`nThis is Smart App Control." }
        # access denied, virus found, removed by the antivirus, blocked by a policy, Smart App Control
        if (@(5, 225, 226, 1260, 4551) -contains $n) { Blocked $text }
        Fail $text
    }
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $out = New-Object IO.MemoryStream
    $err = New-Object IO.MemoryStream
    $bytes = $latin1.GetBytes($stdin)
    $fed = $bytes.Length -eq 0
    if ($fed) { $p.StandardInput.BaseStream.Close() }
    else { $feed = $p.StandardInput.BaseStream.WriteAsync($bytes, 0, $bytes.Length) }
    $readErr = $p.StandardError.BaseStream.CopyToAsync($err)
    if ($Slow) { Start-Sleep -Milliseconds 700 }
    $readOut = $p.StandardOutput.BaseStream.CopyToAsync($out)
    $r = @{ Code = 0; Out = ''; Err = ''; Boxes = @(); Hung = ''; Problems = @() }
    $limit = if ($script:hangs -ge 3) { [Math]::Min(10, $Limit) } else { $Limit }
    while (-not $p.WaitForExit(20)) {
        if (-not $fed -and $feed.IsCompleted) {
            try { $p.StandardInput.BaseStream.Close() } catch { }
            $fed = $true
        }
        if ($boxCloser) {
            $box = [RusterTests.Boxes]::CloseOne($p.Id)
            if ($box) { $r.Boxes += Bytes $box }
        }
        if ($clock.Elapsed.TotalSeconds -gt $limit) {
            $script:hangs++
            $r.Hung = "HUNG: still running after $limit seconds, stopped"
            try {
                $p.Refresh()
                $r.Hung += " ($($p.Threads.Count) threads, $([Math]::Round($p.TotalProcessorTime.TotalSeconds, 1)) s of processor time used)"
            } catch { }
            Stop-Tree $p
            break
        }
    }
    if (-not $fed) { try { $p.StandardInput.BaseStream.Close() } catch { } }
    $done = $false
    try { $done = [Threading.Tasks.Task]::WaitAll([Threading.Tasks.Task[]]@($readOut, $readErr), 10000) } catch { }
    if (-not $done -and -not $r.Hung) { $r.Hung = 'the program ended but its output did not' }
    if ($p.HasExited) { $r.Code = $p.ExitCode }
    $r.Out = $latin1.GetString($out.ToArray())
    $r.Err = $latin1.GetString($err.ToArray())
    $r
}

# Fails unless the run ended with $code and exactly the given output. $out/$err $null: not compared.
# $panic: stderr must be one panic line containing one of these texts instead.
function Check($r, [int]$code, $out, $err, [string[]]$panic = @()) {
    $bad = $r.Problems
    if ($r.Hung) { $bad += $r.Hung }
    elseif ($r.Code -ne $code) { $bad += "exit code $(Explain $r.Code), expected $(Explain $code)" }
    if ($null -ne $out -and -not [string]::Equals($out, $r.Out, [StringComparison]::Ordinal)) { $bad += Compare-Output 'stdout' $out $r.Out }
    if ($null -ne $err -and -not [string]::Equals($err, $r.Err, [StringComparison]::Ordinal)) { $bad += Compare-Output 'stderr' $err $r.Err }
    if ($panic.Length -gt 0 -and -not (IsPanic $r.Err $panic)) { $bad += "stderr is not one line `"panic... $($panic -join ' or ')`"" }
    if ($bad.Length -eq 0) { return }
    foreach ($b in $r.Boxes) { $bad += "message box: $(Show $b)" }
    if ($null -eq $err -or $r.Err -eq '') { $bad += Head 'stderr' $r.Err }
    if ($null -eq $out) { $bad += Head 'stdout' $r.Out }
    Fail ($bad -join "`n")
}

function IsPanic([string]$text, [string[]]$wanted) {
    if (-not $text.StartsWith('panic', [StringComparison]::Ordinal)) { return $false }
    if ($text.IndexOf([char]10) -ne $text.Length - 1) { return $false }
    foreach ($w in $wanted) { if ($text.Contains((Bytes $w))) { return $true } }
    $false
}

function TestExe([string]$name) { [IO.Path]::Combine($tests, "$name.exe") }

# ---- the kinds of tests.csv ----

function Test-prog($t) {
    $in = [IO.Path]::Combine($tests, "$($t.Name).stdin")
    $stdin = if ([IO.File]::Exists($in)) { ReadBytes $in } else { '' }
    Check (Run (TestExe $t.Name) -stdin $stdin) 0 (ReadBytes ([IO.Path]::Combine($tests, "$($t.Name).expected"))) ''
}

function Test-panic($t) {
    Check (Run (TestExe $t.Name)) 101 $null $null $t.Want.Split('|')
}

# A window program that writes `ok` or what went wrong to <name>.txt.
function Test-ui($t) {
    $file = [IO.Path]::Combine($work, "$($t.Name).txt")
    [IO.File]::Delete($file)
    $r = Run (TestExe $t.Name)
    $said = if ([IO.File]::Exists($file)) { ReadBytes $file } else { '(it wrote no result file)' }
    if ($said -cne 'ok') { $r.Problems += "the program reports: $(Show $said)" }
    if ($r.Boxes.Length -gt 0) { $r.Problems += 'a message box opened' }
    Check $r 0 '' ''
}

# A window program that must panic in exactly one message box, which this script closes.
function Test-uipanic($t) {
    $r = Run (TestExe $t.Name)
    if (-not $boxCloser) { return (Check $r 101 $null $null $t.Want.Split('|')) }
    Check $r 101 '' $null
    if ($r.Boxes.Length -ne 1 -or -not $r.Boxes[0].Contains((Bytes $t.Want))) {
        Fail "expected one message box with `"$($t.Want)`", got $($r.Boxes.Length): $(($r.Boxes | ForEach-Object { Show $_ }) -join ' / ')"
    }
}

# ruster.exe must write the same bytes as the compiler on Linux that made the pack.
function Test-build($t) {
    $dir = $src
    $file = "$($t.Name).rus"
    if ([IO.Directory]::Exists([IO.Path]::Combine($src, $t.Name))) {
        $dir = [IO.Path]::Combine($src, $t.Name)
        $file = 'main.rus'
    }
    $made = [IO.Path]::Combine($work, 'built.bin')
    [IO.File]::Delete($made)
    Check (Run $ruster "build $file --leak-check -o `"$made`"" $dir) 0 '' ''
    if (-not [string]::Equals((ReadBytes $made), (ReadBytes (TestExe $t.Name)), [StringComparison]::Ordinal)) {
        Fail 'the program built here differs from the one built on Linux'
    }
}

# ---- ruster.exe ----

# A fresh folder under work with copies of the named files from src.
function Fresh([string]$name, [string[]]$copies) {
    $d = [IO.Path]::Combine($work, $name)
    if ([IO.Directory]::Exists($d)) { [IO.Directory]::Delete($d, $true) }
    [void][IO.Directory]::CreateDirectory($d)
    foreach ($c in $copies) { [IO.File]::Copy([IO.Path]::Combine($src, $c), [IO.Path]::Combine($d, $c)) }
    $d
}

$tour = { ReadBytes ([IO.Path]::Combine($src, 'tour.expected')) }
$polish = [regex]::Unescape('za\u017c\u00f3\u0142\u0107 g\u0119\u015bl\u0105')

function Test-ruster-run {
    Check (Run $ruster 'run tour.rus' (Fresh 'run' 'tour.rus')) 0 (& $tour) ''
}

function Test-ruster-build {
    $d = Fresh 'build' 'tour.rus'
    Check (Run $ruster 'build tour.rus' $d) 0 '' ''
    Check (Run ([IO.Path]::Combine($d, "tour$exe")) '' $d) 0 (& $tour) ''
}

function Test-ruster-run-with-output-name {
    $d = Fresh 'output' 'tour.rus'
    Check (Run $ruster 'run tour.rus -o tourx.exe' $d) 0 (& $tour) ''
    if (-not [IO.File]::Exists([IO.Path]::Combine($d, 'tourx.exe'))) { Fail 'tourx.exe was not kept' }
}

function Test-ruster-module-in-subfolder {
    $d = Fresh 'module' @()
    $sub = Fresh ([IO.Path]::Combine('module', 'sub')) @()
    foreach ($f in 'helper.rus', 'tour2.rus') { [IO.File]::Copy([IO.Path]::Combine($src, 'sub', $f), [IO.Path]::Combine($sub, $f)) }
    Check (Run $ruster "build $([IO.Path]::Combine('sub', 'tour2.rus'))" $d) 0 '' ''
    Check (Run ([IO.Path]::Combine($sub, "tour2$exe")) '' $d) 0 "hello from sub folder`n" ''
}

# os.args, os.env, os.exit
function Test-ruster-run-with-arguments {
    $d = Fresh 'args' 'args.rus'
    $env:RUSTER_TEST = "x=1 $polish"
    try { $r = Run $ruster "run args.rus --leak-check -- a `"b c`" `"`" --leak-check `"q\`"`" `"$polish`"" $d }
    finally { $env:RUSTER_TEST = $null }
    Check $r 7 (Bytes "[a]`n[b c]`n[]`n[--leak-check]`n[q`"]`n[$polish]`nRUSTER_TEST=x=1 $polish`nRUSTER_EMPTY is not set`n") ''
}

function Test-ruster-run-panic {
    Check (Run $ruster 'run panic.rus' (Fresh 'panic' 'panic.rus')) 101 '' "panic at panic.rus:3: index out of bounds`n"
}

function Test-ruster-error-message {
    $d = Fresh 'error' @()
    [IO.File]::WriteAllText([IO.Path]::Combine($d, 'bad.rus'), "fn main():`r`n    print(missing)`r`n", $utf8)
    Check (Run $ruster 'build bad.rus' $d) 1 '' "bad.rus:2:11: error: unknown name 'missing'`n"
}

# `use autofix`: right output, the fixes on stderr, the source untouched.
function Autofix([string]$folder, [string]$name, [string]$newline) {
    $d = Fresh $folder @()
    $path = [IO.Path]::Combine($d, "$name.rus")
    $text = (ReadBytes ([IO.Path]::Combine($src, 'autofix.rus'))).Replace("`n", $newline)
    [IO.File]::WriteAllBytes($path, $latin1.GetBytes($text))
    $fixes = (ReadBytes ([IO.Path]::Combine($src, 'autofix.fixes'))).Replace('autofix.rus:', (Bytes "$name.rus:"))
    Check (Run $ruster "run `"$name.rus`"" $d) 0 (ReadBytes ([IO.Path]::Combine($src, 'autofix.expected'))) $fixes
    if (-not [string]::Equals((ReadBytes $path), $text, [StringComparison]::Ordinal)) { Fail 'the source file was changed' }
}
function Test-autofix { Autofix 'fix' 'autofix' "`n" }
function Test-autofix-CRLF-source { Autofix 'fixcrlf' 'autofix' "`r`n" }
function Test-autofix-polish-path { Autofix "nowy folder $polish" $polish "`r`n" }

# Full paths with spaces and Polish letters, for the source, for -o and for the default output name.
function Test-ruster-polish-path {
    $d = Fresh "nowy folder $polish" @()
    $file = [IO.Path]::Combine($d, "$polish.rus")
    [IO.File]::Copy([IO.Path]::Combine($src, 'tour.rus'), $file)
    $out = [IO.Path]::Combine($d, "wynik $polish.exe")
    Check (Run $ruster "build `"$file`" -o `"$out`"") 0 '' ''
    Check (Run $out '' $d) 0 (& $tour) ''
    Check (Run $ruster "build `"$file`"") 0 '' ''
    Check (Run ([IO.Path]::Combine($d, "$polish$exe")) '' $d) 0 (& $tour) ''
    [IO.File]::Copy([IO.Path]::Combine($src, 'panic.rus'), $file, $true)
    Check (Run $ruster "run `"$polish.rus`"" $d) 101 '' (Bytes "panic at $polish.rus:3: index out of bounds`n")
}

# ---- large output: 100,000 lines ----

$big = { ReadBytes ([IO.Path]::Combine($src, 'big_output.expected')) }
function Counted {
    $n = 100000
    "$n lines, $((& $big).Length - $n) bytes`n"
}
# A command line of the system shell, with work as the current folder.
function Shell([string]$line) {
    if ($win) { Run "$env:SystemRoot\System32\cmd.exe" "/d /c $line" }
    else { Run '/bin/sh' "-c `"$($line.Replace('\', '/'))`"" }
}

function Test-big-output-to-pipe { Check (Run (TestExe 'big_output')) 0 (& $big) '' }
function Test-big-output-to-slow-reader { Check (Run (TestExe 'big_output') -Slow) 0 (& $big) '' }
function Test-big-output-to-file {
    $file = [IO.Path]::Combine($work, 'big.txt')
    [IO.File]::Delete($file)
    Check (Shell '..\tests\big_output.exe > big.txt') 0 '' ''
    $got = ReadBytes $file
    if (-not [string]::Equals($got, (& $big), [StringComparison]::Ordinal)) { Fail (Compare-Output 'the file' (& $big) $got) }
}
function Test-big-output-to-program { Check (Shell '..\tests\big_output.exe | ..\tests\count_input.exe') 0 (Counted) '' }
function Test-big-input-from-file {
    [IO.File]::WriteAllBytes([IO.Path]::Combine($work, 'bigin.txt'), $latin1.GetBytes((& $big)))
    Check (Shell '..\tests\count_input.exe < bigin.txt') 0 (Counted) ''
}

# Every file of the pack, the ones for the by-hand part too.
function Test-all-files-are-here {
    $gone = @([IO.File]::ReadAllLines([IO.Path]::Combine($files, 'contents.txt')) | Where-Object { -not [IO.File]::Exists([IO.Path]::Combine($top, $_)) })
    if ($gone.Length -gt 0) { Blocked "$($gone.Length) files are missing, an antivirus probably removed them:`n    $(($gone | Select-Object -First 20) -join "`n    ")" }
}

# ---- report ----

function Save([string]$verdict) {
    $t = @($verdict) + $info + @($notes | Select-Object -Unique)
    if ($fails.Length -gt 0) { $t += @('', '==== FAILED ====') + $fails }
    $t += @('', '==== PASSED ====') + $passes
    $text = [regex]::Replace(($t -join "`n") + "`n", '\r?\n', "`r`n")
    [IO.File]::WriteAllText($report, $text, (New-Object Text.UTF8Encoding $true))
}

function Setup {
    if ($win) {
        try {
            $cv = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
            $build = [int]$cv.CurrentBuildNumber
            $name = if ($build -ge 22000) { 'Windows 11' } else { 'Windows 10' } # ProductName says 10 on 11 too
            $script:info += "$name, build $build.$($cv.UBR), $env:PROCESSOR_ARCHITECTURE"
        } catch { $script:info += "$([Environment]::OSVersion.VersionString), $env:PROCESSOR_ARCHITECTURE" }
        try { $dpi = (Get-ItemProperty 'HKCU:\Control Panel\Desktop\WindowMetrics').AppliedDPI } catch { $dpi = 96 }
        $script:info += "Display scaling: $([Math]::Round($dpi * 100 / 96))%"
    } else {
        $script:info += "$([Environment]::OSVersion.VersionString) (not Windows: a trial of the test script)"
    }
    $script:info += "Processor cores: $([Environment]::ProcessorCount), PowerShell $($PSVersionTable.PSVersion)"
    $script:info += "Folder: $top"
    $script:info += "Started: $([DateTime]::Now.ToString('yyyy-MM-dd HH:mm:ss'))"
    Save 'NOT FINISHED: stopped while starting'

    # Without this .NET puts a byte order mark in front of every program's input when the code page is UTF-8.
    try { [Console]::InputEncoding = $utf8 } catch { $script:info += "Note: could not set the input encoding: $_" }
    if ($win) {
        try { Get-ChildItem -LiteralPath $top -Recurse -File | Unblock-File } catch { $script:info += "Note: could not unblock the files: $_" }
        try {
            Add-Type -TypeDefinition ([IO.File]::ReadAllText([IO.Path]::Combine($files, 'boxes.cs')))
            [void][RusterTests.Boxes]::SetErrorMode(3) # inherited: exit codes instead of system error boxes
            $script:boxCloser = $true
        } catch {
            $script:info += "Note: message boxes had to be closed by hand: $($_.Exception.Message)"
            Write-Host 'Please click OK on every error box that opens.'
        }
    }
    try { if ([IO.Directory]::Exists($work)) { [IO.Directory]::Delete($work, $true) } } catch { }
    [void][IO.Directory]::CreateDirectory($work)
}

try {
    Write-Host 'Ruster tests: about 2 minutes. Windows and error boxes open and close by themselves.'
    Write-Host 'Please do not click or type until it says "Finished".'
    Write-Host ''
    Setup
    $plan = @()
    $add = { param($label, $test, $times, $row) New-Object PSObject -Property @{ Label = $label; Test = $test; Times = $times; Row = $row } }
    $plan += & $add 'all files are here' 'Test-all-files-are-here' 1 $null
    $rows = @(Import-Csv -LiteralPath ([IO.Path]::Combine($files, 'tests.csv')))
    foreach ($row in $rows) { $plan += & $add $row.Name "Test-$($row.Kind)" ([int]$row.Times) $row }
    foreach ($n in 'big-output-to-pipe', 'big-output-to-slow-reader', 'big-output-to-file', 'big-output-to-program', 'big-input-from-file',
        'ruster-run', 'ruster-build', 'ruster-run-with-output-name', 'ruster-module-in-subfolder', 'ruster-run-with-arguments', 'ruster-run-panic', 'ruster-error-message',
        'ruster-polish-path', 'autofix', 'autofix-CRLF-source', 'autofix-polish-path') { $plan += & $add $n.Replace('-', ' ') "Test-$n" 1 $null }
    foreach ($row in $rows) { $plan += & $add "ruster.exe builds $($row.Name)" 'Test-build' 1 $row }

    foreach ($t in $plan) {
        Save "NOT FINISHED: stopped during test `"$($t.Label)`" ($($passes.Length + $fails.Length) of $($plan.Length) done, $($fails.Length) failed)"
        $clock = [Diagnostics.Stopwatch]::StartNew()
        $round = 0
        try {
            while ($round -lt $t.Times) {
                $round++
                $why = $null
                if ($null -ne $t.Row) { & $t.Test $t.Row } else { & $t.Test }
            }
            $many = if ($t.Times -gt 1) { "$($t.Times) times, " } else { '' }
            $passes += "PASS $($t.Label) ($many$([Math]::Round($clock.Elapsed.TotalSeconds, 1).ToString([Globalization.CultureInfo]::InvariantCulture)) s)"
            Write-Host "PASS $($t.Label)"
        } catch {
            if (-not $why) { $why = "mistake in the test script: $_ $($_.InvocationInfo.PositionMessage)" }
            $many = if ($t.Times -gt 1) { " (run $round of $($t.Times))" } else { '' }
            $fails += "FAIL $($t.Label)$many`n  " + $why.TrimEnd().Replace("`n", "`n  ") + "`n"
            Write-Host "FAIL $($t.Label)" -ForegroundColor Red
        }
    }
    $verdict = if ($fails.Length -gt 0) { "FAILED: $($fails.Length) of $($plan.Length)" } else { "ALL PASSED: $($passes.Length)" }
    Save $verdict
    Write-Host ''
    Write-Host $verdict
} catch {
    $text = "NOT FINISHED: the test script stopped: $_ $($_.InvocationInfo.PositionMessage)"
    Write-Host $text
    Save $text
    exit 1
}
