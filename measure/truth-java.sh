#!/bin/sh
# Builds the truth for one Java repository: call sites, imports, and the files javac read (the shape and counting contract are at the top of measure/truth-java/Truth.java).
# Usage: measure/truth-java.sh <repository folder> <output prefix>
#   Writes: <prefix>.truth.jsonl, <prefix>.imports.jsonl, <prefix>.files.jsonl, <prefix>.fields.jsonl (fields and enum constants, for properties-compare.mjs), and a summary on stderr
# Needs: docker and the eclipse-temurin:21-jdk image. The host does not need Java.
# TRUTH_JAVA_JARS is a folder of library jars (measure/truth-java/jars.mjs downloads them). If given, those jars go on the class path; otherwise only the JDK is used.
#
# The downloaded repository's code is never run, and nothing is written to the repository.
#   - Maven, Gradle and the repository's scripts are not run. javac is called as a library up to type checking, and no class files are written.
#   - The network is off (--network none). The repository and jar folder are mounted read-only.
#   - Annotation processors are not run (-proc:none). A decoy processor (Canary.java) is put on the class path, and the run fails if javac loaded it.
#   - Fails if the repository is writable. Compares the repository's file list and content hashes before and after the run, and fails if they differ.
# The JDK is the image's (21) and --release is not given. The version appears in the summary. Memory is capped at 1500MB for the container and 1100MB heap.
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
repo=$(cd "$1" && pwd -P)
mkdir -p "$(dirname "$2")"
out=$(cd "$(dirname "$2")" && pwd -P)
name=$(basename "$2")
set --
if [ -n "${TRUTH_JAVA_JARS:-}" ]; then set -- -v "$(cd "$TRUTH_JAVA_JARS" && pwd -P)":/jars:ro; fi
started=$(date +%s)

docker run --rm --network none --memory 1500m "$@" \
  -v "$repo":/repo:ro -v "$here/measure/truth-java":/tool:ro -v "$out":/out -e NAME="$name" \
  eclipse-temurin:21-jdk sh -c '
    set -eu
    mkdir -p /build /shim /canary/META-INF/services
    javac -proc:none -d /build /tool/Truth.java
    javac -proc:none -d /canary /tool/Canary.java
    echo Canary > /canary/META-INF/services/javax.annotation.processing.Processor
    if touch /repo/.truth-java 2>/dev/null; then echo "the repository is writable" >&2; exit 1; fi
    state() { (cd /repo && find . | sort && find . -type f -exec sha256sum {} + | sort) | sha256sum; }
    before=$(state)
    classpath=/canary$(find /jars -name "*.jar" 2>/dev/null | sort | sed "s/^/:/" | tr -d "\n")
    status=0
    java -Xmx1100m -cp /build Truth /repo "/out/$NAME" "$classpath" || status=$?
    if [ -e /shim/processed ]; then echo "an annotation processor ran" >&2; exit 1; fi
    if [ "$before" != "$(state)" ]; then echo "the repository changed" >&2; exit 1; fi
    echo "  0 annotation processor runs (decoy not called), repository read-only and hash same as before the run (${before%% *})" >&2
    exit $status'
echo "  $name: $(($(date +%s) - started))s" >&2
