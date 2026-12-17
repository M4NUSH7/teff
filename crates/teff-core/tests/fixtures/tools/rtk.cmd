@echo off
rem Fake rtk for the shell tool tests: the argument after "rewrite" picks the behaviour.
if "%~1" neq "rewrite" exit /b 9
if "%~2"=="--" shift /1
if "%~2"=="rtk-0" (echo echo REWRITTEN-0& exit /b 0)
if "%~2"=="rtk-1" exit /b 1
if "%~2"=="rtk-2" exit /b 2
if "%~2"=="rtk-3" (echo echo REWRITTEN-3& exit /b 3)
if "%~2"=="rtk-garbage" (echo ??garbage??& exit /b 42)
if "%~2"=="rtk-empty" exit /b 0
exit /b 9
