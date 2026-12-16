#!/bin/bash
# Builds target/winpack/ (Windows test pack + ruster.exe) and zips it. Run from anywhere.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
cargo build --release -q
cargo build --release -q --target x86_64-pc-windows-gnu
rus=$root/target/release/ruster
pack=$root/target/winpack
rm -rf "$pack"; mkdir -p "$pack"
bat=$pack/run-tests.bat

cat > "$bat" <<'B'
@echo off
cd /d "%~dp0"
set pass=0
set fail=0
if exist results.txt del results.txt
B

# $1 name, $2 expected stdout file, $3 optional stdin file
add_prog() {
  cp "$2" "$pack/$1.expected"
  [ -n "${3:-}" ] && [ -f "$3" ] && cp "$3" "$pack/$1.stdin"
  echo "call :prog $1" >> "$bat"
}

for src in tests/programs/*.rus tests/programs/*/main.rus tests/panics/*.rus tests/panics/*/main.rus; do
  [ -f "$src" ] || continue
  dir=$(dirname "$src")
  if [ "$(basename "$src")" = main.rus ]; then name=$(basename "$dir"); files=$dir/*.rus; stem=$dir/main; else name=$(basename "$src" .rus); files=$src; stem=${src%.rus}; fi
  "$rus" build --target windows --leak-check "$src" -o "$pack/$name.exe" # as the Linux harness runs them
  if [[ $src == tests/panics/* ]]; then
    want=$(grep -m1 '^# panic:' "$src" | sed 's/^# panic: *//')
    echo "call :panic $name \"$want\"" >> "$bat"
  else
    add_prog "$name" "$stem.expected" "$stem.stdin"
  fi
done

# Windows-only file test, relative path next to the exe.
"$rus" build --target windows tools/winpack/win_files.rus -o "$pack/win_files.exe"
add_prog win_files tools/winpack/win_files.expected

cat >> "$bat" <<'B'
echo %pass% passed, %fail% failed
>>results.txt echo %pass% passed, %fail% failed
pause
exit /b
:ok
echo PASS %~1
>>results.txt echo PASS %~1
set /a pass+=1 >nul
exit /b
:bad
echo FAIL %~1: %~2
>>results.txt echo FAIL %~1: %~2
set /a fail+=1 >nul
exit /b
:prog
if exist "%~1.stdin" (set "inp=%~1.stdin") else (set "inp=NUL")
"%~1.exe" < "%inp%" > "%~1.out" 2> "%~1.err"
set rc=%ERRORLEVEL%
if not "%rc%"=="0" goto :badrc
for %%F in ("%~1.err") do if %%~zF GTR 0 goto :baderr
fc /b "%~1.out" "%~1.expected" >nul
if errorlevel 1 goto :badout
call :ok %~1
exit /b
:badrc
call :bad %~1 "exit code %rc%"
exit /b
:baderr
call :bad %~1 "unexpected stderr"
exit /b
:badout
call :bad %~1 "stdout differs from expected"
exit /b
:panic
"%~1.exe" < NUL > "%~1.out" 2> "%~1.err"
set rc=%ERRORLEVEL%
if not "%rc%"=="101" goto :badrc
findstr /c:"%~2" "%~1.err" >nul
if errorlevel 1 goto :badmsg
call :ok %~1
exit /b
:badmsg
call :bad %~1 "stderr lacks %~2"
exit /b
B
sed -i 's/$/\r/' "$bat"

# ruster.exe + compiler test: plain build/run, `-o` with a bare name, a module in a subfolder, a panic's exit code
cp target/x86_64-pc-windows-gnu/release/ruster.exe "$pack/"
cp -r tools/winpack/tour.rus tools/winpack/panic.rus tools/winpack/sub "$pack/"
cat > "$pack/run-compiler-test.bat" <<'B'
@echo off
cd /d "%~dp0"
echo === ruster.exe run tour.rus ===
ruster.exe run tour.rus
echo === ruster.exe build tour.rus, then tour.exe ===
ruster.exe build tour.rus
tour.exe
echo === ruster.exe run tour.rus -o tourx.exe: same output, tourx.exe kept ===
ruster.exe run tour.rus -o tourx.exe
if exist tourx.exe (echo tourx.exe kept) else (echo tourx.exe MISSING)
echo === ruster.exe build sub\tour2.rus, then sub\tour2.exe: expect "hello from sub folder" ===
ruster.exe build sub\tour2.rus
sub\tour2.exe
echo === ruster.exe run panic.rus: expect "panic at panic.rus:3: index out of bounds" and errorlevel=101 ===
ruster.exe run panic.rus
echo errorlevel=%ERRORLEVEL%
pause
B

# console input test (typed by hand: the UTF-16 console path); echo.exe is called as .\echo.exe, since cmd reads `echo.exe` as `echo.`
"$rus" build --target windows tools/winpack/echo.rus -o "$pack/echo.exe"
cat > "$pack/echo-test.bat" <<'B'
@echo off
chcp 65001 >nul
cd /d "%~dp0"
echo Console input test. Type these two lines, Enter after each, then press Enter on an empty line:
echo     zażółć gęślą jaźń
echo     héllo 😀
echo (for the emoji press Win+. and pick the grinning face, or paste it)
echo Expected answers:
echo     you typed: zażółć gęślą jaźń (26 bytes)
echo     you typed: héllo 😀 (11 bytes)
echo.
.\echo.exe
echo.
echo End-of-input test: type Ctrl+Z then Enter; it should stop without printing anything.
.\echo.exe
echo done
pause
B
# GUI tests (no console): self-tests judged by ui-tests.bat, plus the manual notes window and canvas demo.
for n in ui_click ui_reentry ui_text ui_closed ui_canvas ui_draw_outside ui_panic_in_click ui_panic_in_draw ui_threads notes_window canvas_demo; do
  "$rus" build --target windows --leak-check "tools/winpack/$n.rus" -o "$pack/$n.exe"
done
cat > "$pack/ui-tests.bat" <<'B'
@echo off
chcp 65001 >nul
cd /d "%~dp0"
set pass=0
set fail=0
if exist ui-results.txt del ui-results.txt
call :t ui_click 0 1
call :t ui_reentry 0 1
call :t ui_text 0 1
call :t ui_threads 0 1
echo ui_closed shows an error box on purpose - click OK
call :t ui_closed 101 0
echo ui_canvas shows a window for a few seconds and closes it by itself - if it stays open, close it: that is a FAIL
call :t ui_canvas 0 1
echo ui_draw_outside shows an error box on purpose - click OK
call :t ui_draw_outside 101 0
echo ui_panic_in_click shows an error box on purpose - click OK
call :t ui_panic_in_click 101 0
echo ui_panic_in_draw shows an error box on purpose - click OK
call :t ui_panic_in_draw 101 0
echo %pass% passed, %fail% failed
>>ui-results.txt echo %pass% passed, %fail% failed
pause
exit /b
:t
if exist "%~1.txt" del "%~1.txt"
start "" /wait "%~1.exe"
set rc=%ERRORLEVEL%
if not "%rc%"=="%~2" (call :bad %~1 "exit code %rc%, expected %~2" & exit /b)
if "%~3"=="0" (call :ok %~1 & exit /b)
set "line="
if exist "%~1.txt" set /p line=<"%~1.txt"
if not "%line%"=="ok" (call :bad %~1 "result file says: %line%" & exit /b)
call :ok %~1
exit /b
:ok
echo PASS %~1
>>ui-results.txt echo PASS %~1
set /a pass+=1 >nul
exit /b
:bad
echo FAIL %~1: %~2
>>ui-results.txt echo FAIL %~1: %~2
set /a fail+=1 >nul
exit /b
B
cp tools/winpack/ui-manual-test.txt "$pack/ui-manual-test.txt"
sed -i 's/$/\r/' "$pack/ui-tests.bat" "$pack/ui-manual-test.txt" "$pack/run-compiler-test.bat" "$pack/echo-test.bat"
printf 'Ruster Windows test pack\r\n1. Unzip the whole zip into a folder.\r\n2. Double-click run-tests.bat; it prints PASS/FAIL per test and a summary.\r\n3. Results are also saved in results.txt next to it; paste that file back.\r\n4. Double-click run-compiler-test.bat to try ruster.exe (compiler for Windows); each step says what to expect.\r\n5. Double-click echo-test.bat and type what it asks (console input with Polish letters and an emoji).\r\n6. Double-click ui-tests.bat (GUI self-tests; four show an error box on purpose, click OK); results in ui-results.txt.\r\n7. Follow ui-manual-test.txt with notes_window.exe and canvas_demo.exe.\r\n8. Press a key at the end to close each window.\r\nWindows Defender / antivirus may flag tiny unsigned test programs; if a test FAILs with "Access is denied" or the file disappears, that is the antivirus.\r\n' > "$pack/README.txt"

rm -f "$pack/ruster-windows-tests.zip"
(cd "$pack" && zip -qr ruster-windows-tests.zip .)
echo "$pack/ruster-windows-tests.zip"
