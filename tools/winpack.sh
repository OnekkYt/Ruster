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
set skip=0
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
  if grep -q '/tmp/' $files; then echo "echo SKIP $name: uses /tmp paths& echo SKIP $name: uses /tmp paths>>results.txt& set /a skip+=1>nul" >> "$bat"; continue; fi
  "$rus" build --target windows "$src" -o "$pack/$name.exe"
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
if not "%skip%"=="0" echo %skip% skipped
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

# ruster.exe + compiler test
cp target/x86_64-pc-windows-gnu/release/ruster.exe "$pack/"
cp tools/winpack/tour.rus "$pack/"
printf '@echo off\r\ncd /d "%%~dp0"\r\necho === ruster.exe run tour.rus ===\r\nruster.exe run tour.rus\r\necho === ruster.exe build tour.rus, then tour.exe ===\r\nruster.exe build tour.rus\r\ntour.exe\r\npause\r\n' > "$pack/run-compiler-test.bat"
printf 'Ruster Windows test pack\r\n1. Unzip the whole zip into a folder.\r\n2. Double-click run-tests.bat; it prints PASS/FAIL per test and a summary.\r\n3. Results are also saved in results.txt next to it; paste that file back.\r\n4. Double-click run-compiler-test.bat to try ruster.exe (compiler for Windows).\r\n5. Press a key at the end to close the window.\r\nWindows Defender / antivirus may flag tiny unsigned test programs; if a test FAILs with "Access is denied" or the file disappears, that is the antivirus.\r\n' > "$pack/README.txt"

rm -f "$pack/ruster-windows-tests.zip"
(cd "$pack" && zip -qr ruster-windows-tests.zip .)
echo "$pack/ruster-windows-tests.zip"
