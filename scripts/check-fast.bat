@echo off
setlocal

cd /d "%~dp0.." || exit /b 1

if defined KEEPPEEK_PYTHON (
        set "PYTHON_CMD=%KEEPPEEK_PYTHON%"
) else (
        where python >nul 2>&1
        if errorlevel 1 (
                echo Python 3.12 is required. 1>&2
                exit /b 1
        )
        set "PYTHON_CMD=python"
)

"%PYTHON_CMD%" scripts\check_fast.py %* || exit /b 1
