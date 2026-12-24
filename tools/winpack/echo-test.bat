@echo off
chcp 65001 >nul
cd /d "%~dp0"
echo Type these two lines, Enter after each, then press Enter on an empty line:
echo     zażółć gęślą jaźń
echo     héllo 😀
echo (for the emoji press Win+. and pick the grinning face, or paste it)
echo Expected answers:
echo     you typed: zażółć gęślą jaźń (26 bytes)
echo     you typed: héllo 😀 (11 bytes)
echo.
.\echo.exe
echo.
echo Now press Ctrl+Z, then Enter: it should stop without printing anything.
.\echo.exe
echo done
pause
