#!/bin/sh
# Java 저장소 하나의 정답을 만든다: 호출하는 곳, import, javac 가 읽은 파일(measure/truth-java/Truth.java 맨 위에 꼴과 세는 계약이 있다).
# 사용: measure/truth-java.sh <저장소 폴더> <결과 앞머리>
#   쓰는 것: <앞머리>.truth.jsonl, <앞머리>.imports.jsonl, <앞머리>.files.jsonl, 표준 오류에 요약
# 필요: docker, eclipse-temurin:21-jdk 이미지. 호스트에는 Java 가 없어도 된다.
# TRUTH_JAVA_JARS 는 라이브러리 jar 를 둔 폴더다(measure/truth-java/jars.mjs 가 받아 둔다). 주면 그 jar 를 클래스 경로에 놓고, 주지 않으면 JDK 만으로 푼다.
#
# 내려받은 저장소의 코드는 실행하지 않고, 저장소에는 아무것도 쓰지 않는다.
#   - Maven, Gradle, 저장소의 스크립트를 돌리지 않는다. javac 를 라이브러리로 불러 타입 검사까지만 하고 클래스 파일은 만들지 않는다.
#   - 네트워크를 끈다(--network none). 저장소와 jar 폴더는 읽기 전용으로 붙인다.
#   - 어노테이션 처리기를 돌리지 않는다(-proc:none). 클래스 경로에 미끼 처리기(Canary.java)를 놓고, javac 가 그것을 올렸으면 실패한다.
#   - 저장소에 쓸 수 있으면 실패한다. 돌리기 전과 뒤에 저장소의 파일 목록과 내용의 해시를 견줘 다르면 실패한다.
# JDK 는 이미지의 것(21)이고 --release 를 주지 않는다. 판 번호는 요약에 나온다. 메모리는 컨테이너 1500MB, 힙 1100MB 로 묶는다.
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
    if touch /repo/.truth-java 2>/dev/null; then echo "저장소에 쓸 수 있다" >&2; exit 1; fi
    state() { (cd /repo && find . | sort && find . -type f -exec sha256sum {} + | sort) | sha256sum; }
    before=$(state)
    classpath=/canary$(find /jars -name "*.jar" 2>/dev/null | sort | sed "s/^/:/" | tr -d "\n")
    status=0
    java -Xmx1100m -cp /build Truth /repo "/out/$NAME" "$classpath" || status=$?
    if [ -e /shim/processed ]; then echo "어노테이션 처리기가 돌았다" >&2; exit 1; fi
    if [ "$before" != "$(state)" ]; then echo "저장소가 달라졌다" >&2; exit 1; fi
    echo "  어노테이션 처리기 0번(미끼가 불리지 않음), 저장소는 읽기 전용이고 해시가 돌리기 전과 같음(${before%% *})" >&2
    exit $status'
echo "  $name: $(($(date +%s) - started))초" >&2
