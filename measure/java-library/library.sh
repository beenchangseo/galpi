#!/bin/sh
# Writes rules/java-library.txt: the public API of the JDK packages below, read by reflection from the JDK itself (Library.java).
# Usage: measure/java-library/library.sh      needs Docker
set -eu
here=$(cd "$(dirname "$0")" && pwd)
packages=""
for package in java.io java.lang java.lang.annotation java.lang.ref java.lang.reflect java.math java.net java.nio java.nio.channels java.nio.charset java.nio.file java.nio.file.attribute \
  java.security java.security.cert java.text java.time java.time.format java.time.temporal java.util java.util.concurrent java.util.concurrent.atomic java.util.concurrent.locks \
  java.util.function java.util.regex java.util.stream javax.net javax.net.ssl; do packages="$packages java.base/$package"; done
# shellcheck disable=SC2086
docker run --rm --network none -v "$here:/work:ro" eclipse-temurin:21-jdk java /work/Library.java $packages > "$here/../../rules/java-library.txt"
