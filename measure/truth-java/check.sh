#!/bin/sh
# 정답 도구가 손으로 적은 답과 같은 답을 내는지 본다. 하나라도 다르면 실패한다.
# 사용: measure/truth-java/check.sh [결과를 둘 폴더]   기본은 target/truth-java-check
#   fixture/ 는 호출의 꼴마다 한 자리씩 둔 작은 Java 소스이고, fixture/expected*.jsonl 은 손으로 적은 답이다.
#   도구의 출력으로 덮어쓰지 않는다. 도구를 고쳐 답이 달라지면 소스를 읽고 손으로 고친다.
#   lib 패키지는 일부러 두지 않았다. 라이브러리 jar 가 없을 때 답이 없다고 해야 하는 자리를 본다.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
out=${1:-"$here/../../target/truth-java-check"}
sh "$here/../truth-java.sh" "$here/fixture" "$out/fixture"
diff "$here/fixture/expected.jsonl" "$out/fixture.truth.jsonl"
diff "$here/fixture/expected.imports.jsonl" "$out/fixture.imports.jsonl"
diff "$here/fixture/expected.files.jsonl" "$out/fixture.files.jsonl"
echo "같음: 호출하는 곳 $(wc -l < "$here/fixture/expected.jsonl" | tr -d ' ')줄, import $(wc -l < "$here/fixture/expected.imports.jsonl" | tr -d ' ')줄, 파일 $(wc -l < "$here/fixture/expected.files.jsonl" | tr -d ' ')줄"
