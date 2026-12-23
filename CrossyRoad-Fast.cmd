@echo off
setlocal
rem Use the release build from this checkout. Keep settings local to this process.
set "exe=%~dp0target\crossy-pgo-use-freeze-native\release\wineglass.exe"
if not exist "%exe%" set "exe=%~dp0target\crossy-pgo-use-page-native\release\wineglass.exe"
if not exist "%exe%" set "exe=%~dp0target\crossy-pgo-use-dispatch-native\release\wineglass.exe"
if not exist "%exe%" set "exe=%~dp0target\fps-native\release\wineglass.exe"
if not exist "%exe%" set "exe=%~dp0target\release\wineglass.exe"
set "ipa=%USERPROFILE%\Downloads\Crossy_Road.ipa"
if not "%~1"=="" set "ipa=%~f1"
if not exist "%exe%" (
    echo Missing release build. Run cargo build --release -p wineglass-cli --bin wineglass from the project directory.
    exit /b 1
)
if not exist "%ipa%" (
    echo Drop Crossy_Road.ipa onto this launcher or place it in Downloads.
    exit /b 1
)
set "WINEGLASS_OFFLINE=1"
set "WINEGLASS_OFFLINE_STORE=1"
set "WINEGLASS_FAST_INSTRUCTION_SLICE=1"
set "WINEGLASS_FAST_WORKER_SLICE=1"
set "WINEGLASS_FAST_SCALAR_FP_MEMORY=1"
set "WINEGLASS_FAST_PAIR_PROBE=1"
set "WINEGLASS_FAST_STRING_PATHS=1"
set "WINEGLASS_FAST_GC_SCAN=1"
set "WINEGLASS_FAST_AUDIO_DSP=1"
set "WINEGLASS_ASTC_CACHE=1"
set "WINEGLASS_ASTC_NATIVE=1"
set "WINEGLASS_FAST_WARMUP_SCAN=1"
set "WINEGLASS_FIX_WARMUP_ACCOUNTING=1"
set "WINEGLASS_METAL_GPU_BATCH=1"
set "WINEGLASS_ENABLE_AUDIO=1"
set "WINEGLASS_DEBUG_REPORT="
set "WINEGLASS_GUEST_CALLBACK_PROFILE="
set "WINEGLASS_CALLBACK_PC_BINS="
set "WINEGLASS_FRAME_STUTTER_TRACE=1"
"%exe%" run "%ipa%"
exit /b %errorlevel%
