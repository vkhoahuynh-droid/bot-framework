#!/bin/sh
# Builds the on-device helper (touch injector + root heap scanner) into
# injector/build/bot-inject.jar (a dex jar for app_process).
# Requires: JDK 17+ and Android SDK (platforms/$PLATFORM + build-tools/$BUILD_TOOLS with d8).
set -eu
SDK="${ANDROID_HOME:-$HOME/Android/Sdk}"
JDK="${JAVA_HOME:-/usr/lib/jvm/default-java}"
PLATFORM="${PLATFORM:-android-35}"
BUILD_TOOLS="${BUILD_TOOLS:-35.0.0}"
HERE="$(cd "$(dirname "$0")" && pwd)"
ANDROID_JAR="$SDK/platforms/$PLATFORM/android.jar"
D8_JAR="$SDK/build-tools/$BUILD_TOOLS/lib/d8.jar"
CLASSES="$HERE/build/classes"
OUT="$HERE/build/bot-inject.jar"
for p in "$ANDROID_JAR" "$D8_JAR" "$JDK/bin/javac"; do
    [ -e "$p" ] || { echo "missing $p (set ANDROID_HOME/JAVA_HOME/PLATFORM/BUILD_TOOLS)" >&2; exit 1; }
done

rm -rf "$CLASSES"
mkdir -p "$CLASSES"
find "$HERE/src" -name '*.java' > "$HERE/build/sources.txt"
"$JDK/bin/javac" -nowarn -encoding UTF-8 -source 1.8 -target 1.8 -bootclasspath "$ANDROID_JAR" -d "$CLASSES" @"$HERE/build/sources.txt"
"$JDK/bin/jar" cf "$HERE/build/classes.jar" -C "$CLASSES" .
"$JDK/bin/java" -cp "$D8_JAR" com.android.tools.r8.D8 --release --min-api 21 \
    --lib "$ANDROID_JAR" --output "$OUT" "$HERE/build/classes.jar"
echo "built $OUT ($(wc -c < "$OUT") bytes)"
