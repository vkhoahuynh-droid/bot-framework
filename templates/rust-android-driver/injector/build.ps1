# Builds the on-device helper (touch injector + root heap scanner) into
# injector/build/bot-inject.jar (a dex jar for app_process).
# Requires: JDK 17+ and Android SDK (platforms/<Platform> + build-tools/<BuildTools> with d8).
param(
    [string]$Sdk = $(if ($env:ANDROID_HOME) { $env:ANDROID_HOME } else { 'C:\Android\Sdk' }),
    [string]$Jdk = $(if ($env:JAVA_HOME) { $env:JAVA_HOME } else { 'C:\Android\jdk-17' }),
    [string]$Platform = 'android-35',
    [string]$BuildTools = '35.0.0'
)
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$androidJar = Join-Path $Sdk "platforms\$Platform\android.jar"
$d8Jar = Join-Path $Sdk "build-tools\$BuildTools\lib\d8.jar"
$classes = Join-Path $here 'build\classes'
$out = Join-Path $here 'build\bot-inject.jar'
foreach ($p in @($androidJar, $d8Jar, (Join-Path $Jdk 'bin\javac.exe'))) {
    if (-not (Test-Path $p)) { throw "missing $p (set -Sdk/-Jdk/-Platform/-BuildTools)" }
}

if (Test-Path $classes) { Remove-Item -Recurse -Force $classes }
New-Item -ItemType Directory -Force $classes | Out-Null

$javacArgs = @('-nowarn', '-encoding', 'UTF-8', '-source', '1.8', '-target', '1.8', '-bootclasspath', $androidJar, '-d', $classes)
$javacArgs += Get-ChildItem -Recurse (Join-Path $here 'src') -Filter *.java | ForEach-Object { $_.FullName }
& (Join-Path $Jdk 'bin\javac.exe') $javacArgs
if ($LASTEXITCODE -ne 0) { throw "javac failed ($LASTEXITCODE)" }

$d8Args = @('-cp', $d8Jar, 'com.android.tools.r8.D8', '--release', '--min-api', '21', '--lib', $androidJar, '--output', $out)
$d8Args += Get-ChildItem -Recurse $classes -Filter *.class | ForEach-Object { $_.FullName }
& (Join-Path $Jdk 'bin\java.exe') $d8Args
if ($LASTEXITCODE -ne 0) { throw "d8 failed ($LASTEXITCODE)" }
Write-Output "built $((Resolve-Path $out).Path) ($((Get-Item $out).Length) bytes)"
