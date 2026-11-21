@echo off
rem nif-ffi C ABI smoke test: build the release static library, compile
rem smoke.cpp against include\nif_api.h with MSVC 14.44 (v143), link,
rem and run it on cube.nif.  Console only, no window.  Exit code 0 = PASS.
rem Run from any directory:  crates\nif-ffi\tests\c_smoke\build_and_run.bat [mt]
rem   (no argument)  dynamic CRT: library built as usual, smoke.cpp compiled /MD
rem   mt             static CRT:  library built with RUSTFLAGS=-C target-feature=+crt-static
rem                  into its own target dir (<target>-mt), smoke.cpp compiled /MT
rem                  (what a consumer that links /MT does).  Output in out-mt\.
rem (A first run of the fresh smoke.exe may be blocked by AV; run it again.)
setlocal
set "HERE=%~dp0"
set "MODE=md"
if /i "%~1"=="mt" set "MODE=mt"
set "VCVARS=C:\Program Files\Microsoft Visual Studio\18\Community\VC\Auxiliary\Build\vcvars64.bat"
call "%VCVARS%" -vcvars_ver=14.44 >nul
if errorlevel 1 (echo vcvars64 -vcvars_ver=14.44 failed & exit /b 1)

pushd "%HERE%..\..\..\.."
if defined CARGO_TARGET_DIR (set "TD=%CARGO_TARGET_DIR%") else (set "TD=%CD%\.cargo-target")
rem Separate target dir: a crt-static build must never mix with the /MD artifacts.
rem These two are single-line IFs on purpose: inside a ( ) block %TD% expands
rem when the whole block is parsed, so CARGO_TARGET_DIR would get the OLD value
rem (cargo would build into the /MD dir while cl links from <target>-mt).
if "%MODE%"=="mt" set "TD=%TD%-mt"
if "%MODE%"=="mt" set "CARGO_TARGET_DIR=%TD%"
if "%MODE%"=="mt" (
  set "RUSTFLAGS=-C target-feature=+crt-static"
  set "CRTFLAG=/MT"
  set "OUT=%HERE%out-mt"
) else (
  set "CRTFLAG=/MD"
  set "OUT=%HERE%out"
)
cargo build --release -p nif-ffi
if errorlevel 1 (popd & echo cargo build failed & exit /b 1)
popd

if not exist "%OUT%" mkdir "%OUT%"
cl /nologo /std:c++17 /EHsc %CRTFLAG% /W4 /WX /I "%HERE%..\..\include" "%HERE%smoke.cpp" /Fo"%OUT%\smoke.obj" /Fe"%OUT%\smoke.exe" /link "%TD%\release\nif_ffi.lib" kernel32.lib ntdll.lib userenv.lib ws2_32.lib dbghelp.lib
if errorlevel 1 (echo compile / link failed & exit /b 1)

if "%MODE%"=="mt" (
  rem Prove the static CRT: the exe must not import the dynamic CRT DLLs.
  dumpbin /dependents "%OUT%\smoke.exe" | findstr /i /c:"vcruntime" /c:"msvcp" /c:"ucrtbase" /c:"api-ms-win-crt" >nul
  if not errorlevel 1 (echo FAIL: smoke.exe still imports the dynamic CRT & exit /b 1)
  echo /MT: smoke.exe has no dynamic CRT import
)

"%OUT%\smoke.exe" "%HERE%cube.nif"
exit /b %errorlevel%
