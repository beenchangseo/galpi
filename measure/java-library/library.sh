#!/bin/sh
# Writes rules/java-library.txt: the public API of the JDK packages and the published libraries below, read by reflection from the JDK and the jars themselves (Library.java).
# Usage: measure/java-library/library.sh      needs Docker, and curl for the jars (Maven Central, kept in target/java-library)
# A library is listed when its methods hand back or take functions over the caller's own types. Its types apply only in a file that imports them.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
jars=$here/../../target/java-library
mkdir -p "$jars"
packages=""
for package in java.io java.lang java.lang.annotation java.lang.ref java.lang.reflect java.math java.net java.nio java.nio.channels java.nio.charset java.nio.file java.nio.file.attribute \
  java.security java.security.cert java.text java.time java.time.format java.time.temporal java.util java.util.concurrent java.util.concurrent.atomic java.util.concurrent.locks \
  java.util.function java.util.regex java.util.spi java.util.stream java.util.zip javax.net javax.net.ssl; do packages="$packages java.base/$package"; done
packages="$packages java.logging/java.util.logging"
# library <group path> <artifact> <version> [package...]      without a package: only for the signatures of others to load
library() {
  jar=$2-$3.jar
  [ -f "$jars/$jar" ] || curl -sfL -o "$jars/$jar" "https://repo1.maven.org/maven2/$1/$2/$3/$jar"
  shift 3
  for package in "$@"; do packages="$packages $jar/$package"; done
}
library org/mockito mockito-core 5.25.0 org.mockito org.mockito.invocation org.mockito.stubbing org.mockito.verification
library org/hamcrest hamcrest 3.0
library junit junit 4.13.2 org.junit org.junit.function org.junit.rules org.junit.runner org.junit.runner.notification org.junit.runners org.junit.runners.model
library org/reactivestreams reactive-streams 1.0.4 org.reactivestreams
library org/testng testng 7.13.0
library org/reactivestreams reactive-streams-examples 1.0.4
library org/reactivestreams reactive-streams-tck 1.0.4 org.reactivestreams.tck org.reactivestreams.tck.flow.support
library org/slf4j slf4j-api 2.0.20 org.slf4j org.slf4j.event org.slf4j.helpers org.slf4j.spi
# shellcheck disable=SC2086
docker run --rm --network none -v "$here:/work:ro" -v "$jars:/jars:ro" eclipse-temurin:21-jdk java /work/Library.java $packages > "$jars/list.txt"
mv "$jars/list.txt" "$here/../../rules/java-library.txt"
