@echo off
setlocal
cd /d "%~dp0"

set "VSWHERE=%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe"
if exist "%VSWHERE%" (
    for /f "usebackq tokens=*" %%I in (`"%VSWHERE%" -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath`) do set "VSINSTALL=%%I"
)
if defined VSINSTALL (
    call "%VSINSTALL%\Common7\Tools\VsDevCmd.bat" -arch=amd64
    if errorlevel 1 (
        echo Could not initialize the Visual C++ build environment.
        exit /b 1
    )
)

cargo build --release
if errorlevel 1 (
    echo.
    echo Build failed. Install Rust and Cargo, then run build.bat again.
    pause
    exit /b 1
)
copy /y "target\release\myandroidkit.exe" "MyAndroidKit.exe" >nul
if errorlevel 1 (
    echo.
    echo Build succeeded, but the executable could not be copied to the project folder.
    exit /b 1
)
echo.
echo Build complete: MyAndroidKit.exe
