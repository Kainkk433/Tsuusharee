@echo off
chcp 65001 >nul
title Compilando TsuuShare
cd /d "%~dp0"

where cargo >nul 2>nul
if errorlevel 1 (
  echo [ERRO] Rust nao encontrado. Instale pelo https://rustup.rs e abra este arquivo de novo.
  pause
  exit /b 1
)
where cmake >nul 2>nul
if errorlevel 1 (
  echo [AVISO] CMake nao encontrado no PATH. Instale com:  winget install Kitware.CMake
  echo         ^(feche e abra este arquivo depois de instalar^)
  pause
  exit /b 1
)

echo Compilando... a primeira vez demora de 5 a 15 minutos.
cargo build --release > build-log.txt 2>&1
if errorlevel 1 (
  echo.
  echo [ERRO] A compilacao falhou. O erro completo esta em build-log.txt
  echo        Abra esse arquivo e mande o conteudo para o Claude.
  start notepad build-log.txt
  pause
  exit /b 1
)

copy /y target\release\tsuushare.exe TsuuShare.exe >nul
echo.
echo Pronto! O arquivo TsuuShare.exe esta nesta pasta.
explorer /select,"%~dp0TsuuShare.exe"
pause
