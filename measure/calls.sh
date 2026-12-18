#!/bin/sh
# 엔진의 호출 연결을 TypeScript 컴파일러가 푼 결과와 대조한다(docs/design.md 2절 "호출 연결"의 측정).
# 사용: measure/calls.sh [결과를 둘 폴더]
# 필요: node, cargo, 내려받은 저장소(.corpus/), 컴파일러(prototypes/import-resolve/baseline 에서 npm install --ignore-scripts)
# 내려받은 저장소에는 아무것도 쓰지 않는다. 색인 파일과 정답은 결과 폴더에 둔다.
# 정답은 엔진과 상관없다. 규칙만 고쳐 다시 잴 때는 TRUTH=keep 으로 있는 정답을 그대로 쓴다. ONLY="이름 이름" 이면 그 저장소만 잰다.
# PYTHON=1 이면 Python 저장소(prototypes/python-import/corpus.txt)를 pyright 가 푼 결과와 대조한다. 기본 결과 폴더는 target/measure-calls-python 이다.
#   필요: python3, pyright(prototypes/python-import/baseline 에서 npm install --ignore-scripts)
# GO=1 이면 Go 저장소(prototypes/go-import/corpus.txt)를 go/types 가 푼 결과(measure/truth-go.sh)와 대조한다. 기본 결과 폴더는 target/measure-calls-go 다.
#   필요: docker. 정답은 호출하는 곳과 함께 읽은 파일의 목록(<이름>.files.jsonl)을 낸다. 대조는 그 목록을 쓴다.
# JAVA=1 이면 Java 저장소(prototypes/java-import/corpus.txt)를 javac 가 푼 결과(measure/truth-java.sh)와 대조한다. 기본 결과 폴더는 target/measure-calls-java 다.
#   필요: docker. 라이브러리 jar 를 주려면 TRUTH_JAVA_JARS 를 준다(measure/truth-java.sh). 정답은 Go 처럼 읽은 파일의 목록을 낸다.
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
if [ -n "${JAVA:-}" ]; then list=java-import suffix=-java; elif [ -n "${GO:-}" ]; then list=go-import suffix=-go; elif [ -n "${PYTHON:-}" ]; then list=python-import suffix=-python; else list=import-resolve suffix=; fi
out=${1:-"$here/target/measure-calls$suffix"}
mkdir -p "$out"
cargo build --release --quiet --manifest-path "$here/Cargo.toml"
names=""
while read -r name _; do
  case "$name" in ''|'#'*) continue ;; esac
  case " ${ONLY:-$name} " in *" $name "*) ;; *) continue ;; esac
  # vscode 는 프로젝트 126개를 차례로 컴파일러에 올리고 타입 검사까지 한다. 기본 메모리 한도로는 모자란다.
  if [ "${TRUTH:-}" = keep ] && [ -s "$out/$name.truth.jsonl" ]; then
    :
  elif [ -n "${JAVA:-}" ]; then
    "$here/measure/truth-java.sh" "$here/.corpus/$name" "$out/$name"
  elif [ -n "${GO:-}" ]; then
    "$here/measure/truth-go.sh" "$here/.corpus/$name" "$out/$name"
  elif [ -n "${PYTHON:-}" ]; then
    # 내려받은 코드를 읽는 스크립트다. 그 폴더의 파일을 모듈로 싣지 않게 -I 로 돌린다.
    python3 -I "$here/measure/calls-truth.py" "$here/.corpus/$name" "$out/$name.truth.jsonl"
  else
    node --max-old-space-size=12288 "$here/measure/calls-truth.mjs" "$here/.corpus/$name" "$out/$name.truth.jsonl"
  fi
  rm -f "$out/$name.sqlite" "$out/$name.sqlite-wal" "$out/$name.sqlite-shm"
  "$here/target/release/galpi" index --root "$here/.corpus/$name" --db "$out/$name.sqlite"
  "$here/target/release/galpi" calls --root "$here/.corpus/$name" --db "$out/$name.sqlite" > "$out/$name.calls.jsonl"
  names="$names $name"
done < "$here/prototypes/$list/corpus.txt"
# shellcheck disable=SC2086
node "$here/measure/calls-compare.mjs" "$out" $names
