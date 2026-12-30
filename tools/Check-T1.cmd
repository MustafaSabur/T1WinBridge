@echo off
setlocal
"%~dp0t1winbridge.exe" diagnose
set "check_exit=%errorlevel%"
echo.
echo Review the report before sharing. Leave out personal paths and the prompt.
pause
exit /b %check_exit%
