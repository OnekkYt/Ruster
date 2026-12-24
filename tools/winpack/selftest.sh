#!/bin/bash
# Tries the pack's test script (run.ps1) on Linux programs: a good pack must pass, and every kind of failure must be
# reported as one. Needs PowerShell 7 for Linux (PWSH=<path to pwsh>, no installation needed) and xvfb-run.
# Not covered, Windows only: closing message boxes (compiled here, not run), taskkill, the registry lines, RUN-ME.bat.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
pwsh=${PWSH:-$(command -v pwsh)} || { echo "PowerShell not found: set PWSH" >&2; exit 1; }
bash "$here/../winpack.sh" linux
tmp=$(mktemp -d)
export TMPDIR=$tmp # `ruster run` leaves its program there when it is stopped
trap 'rm -rf "$tmp"' EXIT
fail() { echo "SELFTEST FAILED: $*" >&2; exit 1; }
# With the aliases that only Windows has: an alias wins over a function of the same name.
run() {
  PACK=$1 LIMIT=$2 timeout 600 xvfb-run -a "$pwsh" -NoProfile -Command '
    foreach ($a in "diff", "compare", "sort", "start", "sleep", "cat", "cp", "ls", "man", "mount", "mv", "ps", "rm", "rmdir", "tee", "write") {
      Set-Alias $a Compare-Object -Scope Global -Force }
    & "$env:PACK/files/run.ps1" -Limit $env:LIMIT' > "$tmp/console.txt" 2>&1 || true
}

"$pwsh" -NoProfile -Command "Add-Type -TypeDefinition ([IO.File]::ReadAllText('$here/boxes.cs')) -CompilerOptions '-langversion:5'; [RusterTests.Boxes].FullName" | grep Boxes > /dev/null

good="$tmp/nowy folder zażółć & (1)"
cp -r "$root/target/winpack-linux/pack" "$good"
run "$good" 30
head -1 "$good/ALL-RESULTS.txt" | grep -P '^\xEF\xBB\xBFALL PASSED: \d+\r$' > /dev/null || { cat "$good/ALL-RESULTS.txt" "$tmp/console.txt"; fail "the good pack did not pass"; }
head -1 "$good/ALL-RESULTS.txt"

# The same pack with a short list, and programs that go wrong in every way.
bad=$tmp/bad
cp -r "$root/target/winpack-linux/pack" "$bad"
t=$bad/files/tests
rus=$root/target/release/ruster
echo '"Kind","Name","Want","Times"' > "$bad/files/tests.csv"
bad() { # bad <kind> <name> <want> <times> <source> [expected output]
  printf '%b' "$5" > "$bad/files/src/$2.rus"
  (cd "$bad/files/src" && "$rus" build --leak-check "$2.rus" -o "$t/$2.exe")
  printf '%b' "${6-}" > "$t/$2.expected"
  echo "\"$1\",\"$2\",\"$3\",\"$4\"" >> "$bad/files/tests.csv"
}
bad prog b_good '' 3 'fn main():\n    print("ok")\n' 'ok\n'
bad prog b_wrong '' 1 'fn main():\n    print("a")\n    print("żółw")\n    print("c")\n' 'a\nżółty\nc\n'
bad prog b_case '' 1 'fn main():\n    print("Hello")\n' 'hello\n'
bad prog b_short '' 1 'fn main():\n    print("a")\n' 'a\nb\n'
bad prog b_hang '' 5 'fn main():\n    print("before")\n    while true:\n        let x = 1\n' 'before\nafter\n'
bad prog b_missing '' 1 'fn main():\n    print(1)\n' '1\n'; rm "$t/b_missing.exe"
bad prog b_invalid '' 1 'fn main():\n    print(1)\n' '1\n'; echo nonsense > "$t/b_invalid.exe"
bad prog b_crash '' 1 'fn main():\n    print(1)\n' '1\n'; printf '#!/bin/sh\necho 1\nkill -SEGV $$\n' > "$t/b_crash.exe"
bad prog b_leftover '' 1 'fn main():\n    print(1)\n' '1\n'; printf '#!/bin/sh\necho 1\nsleep 20 &\n' > "$t/b_leftover.exe"
bad panic b_nopanic 'division by zero' 1 'fn main():\n    print(1)\n'
bad panic b_otherpanic 'division by zero' 1 'fn main():\n    let l = [1]\n    print(l[3])\n'
bad ui b_ui '' 1 'use ui\nuse fs\nfn main():\n    match fs.write("b_ui.txt", "wrong size"):\n        ok: return\n        err e: return\n'
printf 'fn main():\n    while true:\n        let x = 1\n' > "$bad/files/src/tour.rus" # hangs as the child of `ruster run`
rm "$bad/by-hand/echo.exe"
run "$bad" 2
r=$bad/ALL-RESULTS.txt
tr -d '\r' < "$r" > "$tmp/r"
cp "$tmp/r" "$root/target/winpack-linux/bad-results.txt" # to look at
want() { grep -F -- "$1" "$tmp/r" > /dev/null || { cat "$tmp/r" "$tmp/console.txt"; fail "the report lacks: $1"; }; }
want 'FAILED: '
want 'an antivirus blocked or removed programs'
want 'FAIL all files are here'
want 'by-hand/echo.exe'
want 'PASS b_good (3 times'
want 'stdout is wrong from line 2 on'
want 'expected żółty'
want 'got      żółw'
want 'FAIL b_case'
want 'got      (end)'
want 'FAIL b_hang (run 1 of 5)'
want 'HUNG: still running after 2 seconds, stopped ('
want 'b_missing.exe is missing'
want 'b_invalid.exe could not be started'
want 'exit code 139, expected 0'
want 'the program ended but its output did not'
want 'exit code 0, expected 101 (a Ruster panic)'
want 'stderr is not one line "panic... division by zero"'
want 'the program reports: wrong size'
want 'FAIL ruster run'
want 'FAIL ruster.exe builds b_crash'
want 'PASS ruster.exe builds b_wrong'
if grep -F 'mistake in the test script' "$tmp/r"; then fail "run.ps1 has a mistake"; fi
sleep 1
if pgrep -f "$bad/files" || pgrep -f ruster_run_; then fail "programs were left running"; fi

# The script itself fails: still a report, never a pass.
rm "$bad/files/tests.csv"
run "$bad" 2
head -1 "$r" | grep 'NOT FINISHED: the test script stopped' > /dev/null || fail "no report after a mistake in the script"
echo "selftest ok"
