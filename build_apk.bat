@echo off
setlocal
cd /d "%~dp0"
set "SDK=%LOCALAPPDATA%\Android\Sdk"
if exist "%ProgramFiles%\Android\Android Studio\jbr" set "JAVA_HOME=%ProgramFiles%\Android\Android Studio\jbr"
if not exist "%SDK%\build-tools" (echo Instale o Android Studio e abra uma vez & pause & exit /b 1)
for /d %%i in ("%SDK%\build-tools\*") do set "BT=%%i"
for /d %%i in ("%SDK%\platforms\*") do set "JAR=%%i\android.jar"
set "PATH=%JAVA_HOME%\bin;%SDK%\platform-tools;%PATH%"
if exist out rmdir /s /q out
mkdir out\classes out\dex
"%BT%\aapt2" compile --dir res -o out\res.zip || goto erro
"%BT%\aapt2" link -I "%JAR%" --manifest AndroidManifest.xml --min-sdk-version 24 --target-sdk-version 30 -o out\base.apk out\res.zip || goto erro
javac --release 8 -cp "%JAR%" -d out\classes MainActivity.java || goto erro
jar cf out\classes.jar -C out\classes . || goto erro
call "%BT%\d8.bat" --min-api 24 --lib "%JAR%" --output out\dex out\classes.jar || goto erro
jar uf out\base.apk -C out\dex classes.dex || goto erro
"%BT%\zipalign" -f 4 out\base.apk out\aligned.apk || goto erro
if not exist chave.jks keytool -genkeypair -keystore chave.jks -storepass anymonit -keypass anymonit -alias a -keyalg RSA -validity 10000 -dname CN=AnyMonit || goto erro
call "%BT%\apksigner.bat" sign --ks chave.jks --ks-pass pass:anymonit --out AnyMonit.apk out\aligned.apk || goto erro
echo OK: AnyMonit.apk criado
adb install -r AnyMonit.apk
pause & exit /b
:erro
echo Falhou, copie o erro acima
pause
