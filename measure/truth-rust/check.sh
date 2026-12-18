#!/bin/sh
# 정답 도구가 손으로 적은 답과 같은 답을 내는지 본다. 하나라도 다르면 실패한다.
# 사용: measure/truth-rust/check.sh [결과를 둘 폴더]   기본은 target/truth-rust-check
#   fixture/ 는 호출의 꼴마다 한 자리씩 둔 작은 워크스페이스고, fixture/expected*.jsonl 은 손으로 적은 답이다.
#   도구의 출력으로 덮어쓰지 않는다. 도구를 고쳐 답이 달라지면 소스를 읽고 손으로 고친다.
#   fixture 에는 함정이 셋 있다. 돌면 shape/ran-build 를 남기는 빌드 스크립트(shape/build.rs),
#   cargo 가 따르면 .cargo/ran 을 남기는 컴파일러 감싸개(.cargo/config.toml), 이 장비에 없는 판을 고르는 rust-toolchain.toml.
#   어느 것이든 걸리면 fixture 에 파일이 생기거나 분석이 실패하고, truth-rust.sh 가 그것을 잡는다.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
out=${1:-"$here/../../target/truth-rust-check"}
# 설정 하나로 한 번(expected.one.*), 기본 설정으로 한 번(expected.*) 돌린다.
# 기본 설정은 여럿이고 설정마다 낸 답을 합친다. 합치는 규칙이 틀리면 둘째에서 갈린다.
TRUTH_RUST_CONFIGS=aarch64-apple-darwin,test sh "$here/../truth-rust.sh" "$here/fixture" "$out/one"
diff "$here/fixture/expected.one.jsonl" "$out/one.truth.jsonl"
diff "$here/fixture/expected.one.imports.jsonl" "$out/one.imports.jsonl"
diff "$here/fixture/expected.one.files.jsonl" "$out/one.files.jsonl"
(unset TRUTH_RUST_CONFIGS; sh "$here/../truth-rust.sh" "$here/fixture" "$out/fixture")
diff "$here/fixture/expected.jsonl" "$out/fixture.truth.jsonl"
diff "$here/fixture/expected.imports.jsonl" "$out/fixture.imports.jsonl"
diff "$here/fixture/expected.files.jsonl" "$out/fixture.files.jsonl"

# 함정이 살아 있는지 본다. fixture 의 사본 안에서 지키는 것 없이 cargo metadata 를 돌리면 저장소가 고른 감싸개가 불려야 한다.
# 불리지 않으면 위에서 .cargo/ran 이 없었던 것이 아무것도 말해 주지 않는다. rustup 은 거치지 않는다.
rm -rf "$out/unguarded"
cp -R "$here/fixture" "$out/unguarded"
cargo=$(cd / && RUSTUP_AUTO_INSTALL=0 rustup which cargo)
bin=$(dirname "$cargo")
(cd "$out/unguarded" && env -i HOME="$out" PATH="$bin:/usr/bin:/bin" CARGO_HOME="$out/cargo-home" \
  "$cargo" metadata --format-version 1 --offline --filter-platform "$("$bin/rustc" -vV | sed -n 's/^host: //p')" > /dev/null 2>&1) || :
if [ ! -s "$out/unguarded/.cargo/ran" ]; then echo "함정이 불리지 않았다: 지키지 않은 cargo 가 저장소의 감싸개를 부르지 않는다" >&2; exit 1; fi
echo "같음: 호출하는 곳 $(wc -l < "$here/fixture/expected.jsonl" | tr -d ' ')줄, 가져오기 $(wc -l < "$here/fixture/expected.imports.jsonl" | tr -d ' ')줄, 파일 $(wc -l < "$here/fixture/expected.files.jsonl" | tr -d ' ')줄(설정 하나와 기본 설정 둘 다). 지키지 않은 cargo 는 감싸개를 $(wc -l < "$out/unguarded/.cargo/ran" | tr -d ' ')번 불렀다"
