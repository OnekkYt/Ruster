#!/bin/bash
# Builds the Windows test pack: target/winpack/pack/ and target/winpack/ruster-windows-tests.zip. Run from anywhere.
# `winpack.sh linux` builds the same pack with Linux programs into target/winpack-linux/pack/, on which
# tools/winpack/selftest.sh tries the test script of the pack (tools/winpack/run.ps1).
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
target=${1:-windows}
cargo build --release -q
rus=$root/target/release/ruster
if [ "$target" = windows ]; then
  cargo build --release -q --target x86_64-pc-windows-gnu
  ruster_exe=target/x86_64-pc-windows-gnu/release/ruster.exe out=$root/target/winpack
else
  ruster_exe=$rus out=$root/target/winpack-linux
fi
mine=$root/tools/winpack
pack=$out/pack
rm -rf "$out"; mkdir -p "$pack"/{by-hand,files/{tests,src/sub}}
csv=$pack/files/tests.csv
echo '"Kind","Name","Want","Times"' > "$csv"

# add <kind> <times> <source>: one automatic test. The source goes along: ruster.exe must build the same bytes from it.
# Built from inside its folder, because the path as given ends up in the panic messages.
add() {
  local kind=$1 times=$2 src=$3 dir base name stem to want=
  dir=$(dirname "$src") base=$(basename "$src") name=$(basename "$src" .rus) stem=${src%.rus} to=$pack/files/src
  if [ "$name" = main ]; then name=$(basename "$dir") to=$to/$name; mkdir "$to"; cp "$dir"/*.rus "$to/"; else cp "$src" "$to/"; fi
  if [ -e "$pack/files/tests/$name.exe" ]; then echo "two tests are called $name" >&2; exit 1; fi
  (cd "$dir" && "$rus" build --target "$target" --leak-check "$base" -o "$pack/files/tests/$name.exe")
  case $kind in
    prog)
      cp "$stem.expected" "$pack/files/tests/$name.expected"
      if [ -f "$stem.stdin" ]; then cp "$stem.stdin" "$pack/files/tests/$name.stdin"; fi ;;
    *panic)
      want=$(grep -m1 '^# panic:' "$src" | sed 's/^# panic: *//') ;;
  esac
  echo "\"$kind\",\"$name\",\"$want\",\"$times\"" >> "$csv"
}

for src in tests/programs/*.rus tests/programs/*/main.rus tests/panics/*.rus tests/panics/*/main.rus; do
  case $src in *thread*|*channel*) times=20 ;; *) times=1 ;; esac # races need several tries
  case $src in tests/panics/*) kind=panic ;; *) kind=prog ;; esac
  add $kind $times "$src"
done
add prog 1 "$mine/win_files.rus"
add panic 30 "$mine/threads_fail_together.rus"
for n in ui_click ui_reentry ui_text ui_canvas ui_layout ui_widgets ui_timer ui_close_focus ui_sizes ui_timers2 ui_images ui_text_canvas; do add ui 1 "$mine/$n.rus"; done
add ui 10 "$mine/ui_threads.rus"
for n in ui_closed ui_draw_outside ui_panic_in_click ui_panic_in_draw ui_closed_row ui_panic_select ui_panic_timer ui_panic_set_ms ui_panic_choose; do add uipanic 1 "$mine/$n.rus"; done
add uipanic 5 "$mine/ui_panic_in_worker.rus"
cp "$mine"/ui_images.{png,jpg} "$pack/files/tests/"

# What run.ps1 needs for its own tests: ruster.exe, sources for it, 100,000 lines of output.
cp "$ruster_exe" "$pack/files/ruster.exe"
cp "$mine"/{tour,panic,autofix,args}.rus "$mine"/{tour,autofix}.expected "$mine/autofix.fixes" "$pack/files/src/"
cp "$mine"/sub/*.rus "$pack/files/src/sub/"
for n in big_output count_input; do
  (cd "$mine" && "$rus" build --target "$target" --leak-check $n.rus -o "$pack/files/tests/$n.exe")
done
seq -f 'line %.0f zażółć gęślą jaźń' 0 99999 > "$pack/files/src/big_output.expected"

# By hand.
for n in echo notes_window canvas_demo widgets_demo; do
  (cd "$mine" && "$rus" build --target "$target" --leak-check $n.rus -o "$pack/by-hand/$n.exe")
done
cp "$mine/echo-test.bat" "$pack/by-hand/"
cp "$mine"/{RUN-ME.bat,READ-ME.txt} "$pack/"
cp "$mine"/{run.ps1,boxes.cs} "$pack/files/"
sed -i 's/$/\r/' "$pack"/{RUN-ME.bat,READ-ME.txt,by-hand/echo-test.bat,files/run.ps1,files/boxes.cs} # cmd misreads LF-only files
if grep -nP '[^\x00-\x7F]' "$pack"/{RUN-ME.bat,READ-ME.txt,files/run.ps1,files/boxes.cs}; then echo "these must be ASCII" >&2; exit 1; fi
(cd "$pack" && find . -type f ! -name contents.txt | sed 's|^\./||' | sort > files/contents.txt)

if [ "$target" = windows ]; then
  # Every test listed is there, every .exe is a valid PE image (ruster.exe has relocations: objdump reads that one).
  RUSTER_PACK=$pack cargo test -q --test run windows_pack_is_complete -- --ignored
  x86_64-w64-mingw32-objdump -p "$pack/files/ruster.exe" | grep 'Subsystem.*(Windows CUI)' >/dev/null
  (cd "$pack" && zip -qr "$out/ruster-windows-tests.zip" .)
  echo "$out/ruster-windows-tests.zip"
fi
