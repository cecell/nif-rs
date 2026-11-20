@echo off
rem nif-ffi C ABI smoke test: build the release static library, compile
rem smoke.cpp against include\nif_api.h with MSVC 14.44 (v143, /MD), link,
rem and run it on cube.nif.  Console only, no window.  Exit code 0 = PASS.
rem Run from any directory:  crates\nif-ffi\tests\c_smoke\build_and_run.bat
rem (A first run of the fresh smoke.exe may be blocked by AV; run it again.)
setlocal
set "HERE=%~dp0"
set "VCVARS=C:\Program Files\Microsoft Visual Studio\18\Community\VC\Auxiliary\Build\vcvars64.bat"
call "%VCVARS%" -vcvars_ver=14.44 >nul
if errorlevel 1 (echo vcvars64 -vcvars_ver=14.44 failed & exit /b 1)

pushd "%HERE%..\..\..\.."
if defined CARGO_TARGET_DIR (set "TD=%CARGO_TARGET_DIR%") else (set "TD=%CD%\.cargo-target")
cargo build --release -p nif-ffi
if errorlevel 1 (popd & echo cargo build failed & exit /b 1)
popd

set "OUT=%HERE%out"
if not exist "%OUT%" mkdir "%OUT%"
cl /nologo /std:c++17 /EHsc /MD /W4 /WX /I "%HERE%..\..\include" "%HERE%smoke.cpp" /Fo"%OUT%\smoke.obj" /Fe"%OUT%\smoke.exe" /link "%TD%\release\nif_ffi.lib" kernel32.lib ntdll.lib userenv.lib ws2_32.lib dbghelp.lib
if errorlevel 1 (echo compile / link failed & exit /b 1)

"%OUT%\smoke.exe" "%HERE%cube.nif"
exit /b %errorlevel%
