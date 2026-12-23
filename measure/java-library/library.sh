#!/bin/sh
# Writes rules/java-library.txt: the public API of the JDK packages and the published libraries below, read by reflection from the JDK and the jars themselves (Library.java).
# Usage: measure/java-library/library.sh      needs Docker, and curl for the jars (Maven Central, kept in target/java-library)
# A library is listed when its methods hand back or take functions over the caller's own types. Its types apply only in a file that imports them.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
jars=$here/../../target/java-library
mkdir -p "$jars"
packages="java.base java.compiler java.logging java.management/java.lang.management java.management/javax.management java.naming java.net.http java.prefs java.sql java.xml jdk.jfr jdk.unsupported java.desktop/java.beans"
# library <group path> <artifact> <version> [package or class...]      without one: only for the signatures of others to load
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
library net/bytebuddy byte-buddy 1.18.3
library org/opentest4j opentest4j 1.3.0
api=org.assertj.core.api
library org/assertj assertj-core 3.27.7 $api $api.exception $api.filter $api.iterable $api.recursive $api.recursive.assertion $api.recursive.comparison \
  org.assertj.core.condition org.assertj.core.data org.assertj.core.description org.assertj.core.error.AssertJMultipleFailuresError org.assertj.core.extractor org.assertj.core.groups org.assertj.core.presentation
# What the code protoc writes extends and calls. The rest of the package is messages written by protoc itself.
runtime=""
for class in AbstractMessage AbstractMessageLite AbstractParser ByteString CodedInputStream CodedOutputStream Descriptors ExtensionRegistry ExtensionRegistryLite GeneratedMessage GeneratedMessageLite \
  GeneratedMessageV3 Internal InvalidProtocolBufferException LazyStringArrayList LazyStringList MapEntry MapField Message MessageLite MessageLiteOrBuilder MessageOrBuilder Parser ProtocolMessageEnum \
  ProtocolStringList RepeatedFieldBuilder RepeatedFieldBuilderV3 SingleFieldBuilder SingleFieldBuilderV3 UnknownFieldSet; do runtime="$runtime com.google.protobuf.$class"; done
# shellcheck disable=SC2086
library com/google/protobuf protobuf-java 4.36.2 $runtime
# shellcheck disable=SC2086
docker run --rm --network none -v "$here:/work:ro" -v "$jars:/jars:ro" eclipse-temurin:21-jdk java /work/Library.java $packages > "$jars/list.txt"
mv "$jars/list.txt" "$here/../../rules/java-library.txt"
