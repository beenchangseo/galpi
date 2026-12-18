#!/bin/sh
# 정답 도구가 손으로 적은 답과 같은 답을 내는지 본다. 하나라도 다르면 실패한다.
# 사용: measure/truth-go/check.sh [결과를 둘 폴더]   기본은 target/truth-go-check
#   fixture/ 는 호출의 꼴마다 한 자리씩 둔 작은 Go 모듈이고, fixture/expected*.jsonl 은 손으로 적은 답이다.
#   도구의 출력으로 덮어쓰지 않는다. 도구를 고쳐 답이 달라지면 소스를 읽고 손으로 고친다.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
out=${1:-"$here/../../target/truth-go-check"}
# 묶음 크기 1 로 한 번 더 돌린다. 그때는 패키지마다 다른 패키지의 함수 본문을 떼고 올리므로, 답이 묶음 크기에 달렸으면 여기서 갈린다.
for size in 40 1; do
  TRUTH_GO_DOCKER="${TRUTH_GO_DOCKER:-} -e TRUTH_GO_BATCH=$size" sh "$here/../truth-go.sh" "$here/fixture" "$out/fixture"
  diff "$here/fixture/expected.jsonl" "$out/fixture.truth.jsonl"
  diff "$here/fixture/expected.imports.jsonl" "$out/fixture.imports.jsonl"
  diff "$here/fixture/expected.files.jsonl" "$out/fixture.files.jsonl"
done
echo "같음: 호출하는 곳 $(wc -l < "$here/fixture/expected.jsonl" | tr -d ' ')줄, import $(wc -l < "$here/fixture/expected.imports.jsonl" | tr -d ' ')줄, 파일 $(wc -l < "$here/fixture/expected.files.jsonl" | tr -d ' ')줄"
