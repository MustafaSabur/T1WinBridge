@echo off
setlocal EnableExtensions DisableDelayedExpansion
rem Build with the compilers from Get-Compiler.ps1. Works without internet.
rem
rem   Build.cmd          compile everything, including the tests, and run none of it
rem   Build.cmd engine   compile the engine only
rem   Build.cmd test     compile, then run the simulated tests
rem
rem No mode installs anything, asks for administrator rights, or opens the T1.
pushd "%~dp0.." || exit /b 1
if not defined T1WINBRIDGE_TOOLS set "T1WINBRIDGE_TOOLS=%LOCALAPPDATA%\T1WinBridgeBuild"
set "TC=%T1WINBRIDGE_TOOLS%"
set "LLVM=%TC%\llvm-mingw-20261215-ucrt-x86_64\bin"
set "RUST=%TC%\rust"
set "RUST_BIN=%RUST%\lib\rustlib\x86_64-pc-windows-gnu\bin"
set "CARGO_HOME=%TC%\cargo"
set "CARGO_TARGET_DIR=%CD%\build\target"
set "CARGO_BUILD_JOBS=4"
set "CARGO_NET_OFFLINE=true"
rem The simulated T1 is slow without this. All checks stay on.
set "CARGO_PROFILE_TEST_OPT_LEVEL=1"
set "CC=%LLVM%\clang.exe"
set "AR=%LLVM%\llvm-ar.exe"
set "WINDRES=%LLVM%\x86_64-w64-mingw32-windres.exe"
set "PATH=%RUST_BIN%\self-contained;%RUST%\bin;%RUST_BIN%;%LLVM%;%SystemRoot%\system32;%SystemRoot%"
set "RUSTFLAGS=-C dlltool=llvm-dlltool.exe -C link-self-contained=yes"
set "CARGO_ENCODED_RUSTFLAGS="
rem This variable makes the engine's build step run native test programs.
set "T1_NATIVE_TESTS="
rem Cargo splits RUSTFLAGS on spaces, so remap paths only if there are none.
if not "%TC: =%"=="%TC%" goto localpaths
if not "%CD: =%"=="%CD%" goto localpaths
set "RUSTFLAGS=-C dlltool=%LLVM%\llvm-dlltool.exe -C link-self-contained=yes --remap-path-prefix=%TC%=toolchain --remap-path-prefix=%CD%=T1WinBridge"
goto configured
:localpaths
echo Local build only. Compiler file paths may contain the Windows account name.
:configured
if not exist "%CC%" goto missing
if not exist "%RUST%\bin\cargo.exe" goto missing

pushd engine
cargo.exe fmt -p t1-windows -p t1-bridge -p t1-platform -p t1-fdr --check
if errorlevel 1 goto failed_inner
cargo.exe clippy -p t1-windows --no-deps --all-targets --locked --offline -- -D warnings
if errorlevel 1 goto failed_inner
cargo.exe test -p t1-windows --lib --locked --offline --no-run
if errorlevel 1 goto failed_inner
popd
if /I "%~1"=="engine" goto success

pushd service
cargo.exe fmt --check
if errorlevel 1 goto failed_inner
cargo.exe clippy --no-deps --all-targets --locked --offline -- -D warnings
if errorlevel 1 goto failed_inner
cargo.exe test --lib --locked --offline --no-run
if errorlevel 1 goto failed_inner
cargo.exe build --release --bins --examples --locked --offline
if errorlevel 1 goto failed_inner
popd
if not exist "%CARGO_TARGET_DIR%\release\T1WinBridgeService.exe" goto failed
if not exist "%CARGO_TARGET_DIR%\release\t1winbridge.exe" goto failed
if not exist "%CARGO_TARGET_DIR%\release\T1WinBridgeApp.exe" goto failed

rem The sign-in tile: the DLL itself, a test build of it, and the test program.
set "OUT=%CD%\build\tile"
if not exist "%OUT%\" mkdir "%OUT%"
if not exist "%OUT%\" goto failed
set "CPP=-std=c++20 -DUNICODE -D_UNICODE -DWINVER=0x0A00 -D_WIN32_WINNT=0x0A00 -DNTDDI_VERSION=0x0A000006 -fno-exceptions -fno-rtti -Wall -Wextra -Werror -O2 -static -fstack-protector-strong -fno-ident -Wl,--no-insert-timestamp -Wl,--dynamicbase -Wl,--high-entropy-va -Wl,--nxcompat"
set "LIBS=-lgdi32 -luser32 -ladvapi32 -lole32 -luuid -lsecur32"
set "TILE=native\provider.cpp native\attempt.cpp native\logon.cpp"
pushd tile
"%WINDRES%" -i native\tile.rc -O coff -o "%OUT%\tile.res.o"
if errorlevel 1 goto failed_inner
"%LLVM%\clang++.exe" %CPP% -s -shared %TILE% native\system.cpp "%OUT%\tile.res.o" native\tile.def %LIBS% -o "%OUT%\T1WinBridgeTile.dll"
if errorlevel 1 goto failed_inner
"%LLVM%\clang++.exe" %CPP% -shared %TILE% tests\simulated.cpp "%OUT%\tile.res.o" native\tile.def %LIBS% -o "%OUT%\T1WinBridgeTileTest.dll"
if errorlevel 1 goto failed_inner
"%LLVM%\clang++.exe" %CPP% -municode tests\contract.cpp tests\simulated.cpp native\attempt.cpp %LIBS% -o "%OUT%\T1TileContract.exe"
if errorlevel 1 goto failed_inner
popd
copy /y "%OUT%\T1WinBridgeTile.dll" "%CARGO_TARGET_DIR%\release\T1WinBridgeTile.dll" >nul
if errorlevel 1 goto failed
echo Programs are in "%CARGO_TARGET_DIR%\release". Nothing was run or installed.
if /I not "%~1"=="test" goto success

pushd engine
cargo.exe test -p t1-windows --lib --locked --offline -- --test-threads=1
if errorlevel 1 goto failed_inner
popd
"%OUT%\T1TileContract.exe"
if errorlevel 1 goto failed
"%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -ExecutionPolicy Bypass -File tools\Test-Installer.ps1
if errorlevel 1 goto failed
set "T1_TILE_CONTRACT=%OUT%\T1TileContract.exe"
pushd service
cargo.exe test --lib --locked --offline -- --test-threads=1
if errorlevel 1 goto failed_inner
popd
:success
popd
exit /b 0
:missing
echo The compilers are not in "%TC%". Run tools\Get-Compiler.ps1 first.
goto failed
:failed_inner
popd
:failed
popd
exit /b 1
