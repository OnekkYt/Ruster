@echo off
title Ruster tests
if not exist "%~dp0files\run.ps1" goto :notunzipped
del "%~dp0ALL-RESULTS.txt" >nul 2>nul
"%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -ExecutionPolicy Bypass -File "%~dp0files\run.ps1"
echo.
if not exist "%~dp0ALL-RESULTS.txt" goto :noresults
echo Finished. Send back the file ALL-RESULTS.txt (it is next to RUN-ME.bat).
pause
exit /b
:noresults
echo The tests could not start and there is no ALL-RESULTS.txt.
echo Please send a screenshot of this window.
pause
exit /b
:notunzipped
echo The test files are not next to RUN-ME.bat.
echo You probably opened it inside the zip: right-click the zip, choose "Extract All...",
echo then double-click RUN-ME.bat in the new folder.
echo If you did extract it, your antivirus removed files: see READ-ME.txt.
pause
