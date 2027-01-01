@echo off
cd /d "%~dp0"
where g++ >nul 2>nul || (echo Instale o MinGW: winget install BrechtSanders.WinLibs.POSIX.UCRT & pause & exit /b 1)
windres app.rc -o app.o || goto erro
g++ -O2 -std=c++17 -static -mwindows anymonit.cpp app.o -o AnyMonit.exe -lws2_32 -lgdiplus -lgdi32 -luser32 -lshell32 -lole32 || goto erro
echo OK: AnyMonit.exe criado
pause & exit /b
:erro
echo Falhou, copie o erro acima
pause
