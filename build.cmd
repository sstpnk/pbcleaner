@echo off
setlocal
cd /d "%~dp0"
set "PBCLEANER_VSWHERE=%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe"
if not exist "%PBCLEANER_VSWHERE%" (
  echo Visual Studio Build Tools with Desktop development with C++ are required.
  exit /b 1
)
for /f "usebackq tokens=*" %%i in (`"%PBCLEANER_VSWHERE%" -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath`) do set "PBCLEANER_VS=%%i"
if not defined PBCLEANER_VS if exist "%ProgramFiles(x86)%\Microsoft Visual Studio\2022\BuildTools\Common7\Tools\VsDevCmd.bat" set "PBCLEANER_VS=%ProgramFiles(x86)%\Microsoft Visual Studio\2022\BuildTools"
if not defined PBCLEANER_VS (
  echo MSVC toolchain could not be located.
  exit /b 1
)
call "%PBCLEANER_VS%\Common7\Tools\VsDevCmd.bat" -no_logo -arch=x64 -host_arch=x64 >nul
if errorlevel 1 exit /b %errorlevel%
if "%~1"=="" (
  cargo build --release --locked
) else (
  cargo %*
)
exit /b %errorlevel%
