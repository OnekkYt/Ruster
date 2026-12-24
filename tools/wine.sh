#!/bin/bash
# Runs a Windows program under Wine: tools/wine.sh app.exe [args]. For a window program put `xvfb-run -a` in front.
# Wine 9's wineserver frees $XDG_RUNTIME_DIR/$TMPDIR and dies with "free(): invalid pointer" when they are set.
unset XDG_RUNTIME_DIR TMPDIR
export LC_ALL=C.UTF-8 WINEDEBUG=${WINEDEBUG:--all} WINEDLLOVERRIDES="mscoree,mshtml="
export WINEPREFIX=${WINEPREFIX:-${TMP:-/tmp}/ruster-wine}
exec wine "$@"
