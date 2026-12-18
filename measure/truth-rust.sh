#!/bin/sh
# Rust 저장소 하나의 정답을 만든다: 호출하는 곳, 가져오기, 분석기가 읽은 파일(measure/truth-rust/main.rs 맨 위에 꼴과 세는 계약이 있다).
# 사용: measure/truth-rust.sh <저장소 폴더> <결과 앞머리>
#   쓰는 것: <앞머리>.truth.jsonl, <앞머리>.imports.jsonl, <앞머리>.files.jsonl, 표준 오류에 요약
#           <앞머리>.cargo.log 는 받기와 분석 중에 불린 cargo, rustc, rustup 명령 전부다.
# 필요: rustup 으로 깐 Rust 툴체인, curl, shasum. 툴체인은 고치지 않는다(rust-src 구성 요소도 깔지 않는다).
# 캐시는 TRUTH_RUST_CACHE(기본 target/truth-rust)에 둔다: 정답 도구의 빌드 결과, 내려받은 크레이트 소스, 표준 라이브러리 소스, Cargo.lock 사본.
# 분석할 설정은 TRUTH_RUST_CONFIGS 로 바꾼다(꼴은 main.rs 맨 위). 기본은 아래 다섯이고 답을 합친다.
#   타깃 셋(macOS, 리눅스, 윈도우)에 test 와 모든 기능을 켠 것, 기본 기능에 test 를 켠 것, test 를 끈 것.
#   설정 하나만으로는 cfg 로 꺼진 코드의 호출을 풀지 못한다. 타깃의 표준 라이브러리는 깔려 있지 않아도 된다(소스로 읽는다).
#
# 내려받은 저장소의 코드는 실행하지 않고, 저장소에는 아무것도 쓰지 않는다.
#   1. 받기: 네트워크를 켜고 cargo fetch 만 한다. 의존 크레이트의 소스를 자료로 받을 뿐 짓지 않는다.
#      표준 라이브러리 소스(rust-src)는 툴체인의 목록(multirust-channel-manifest.toml)에 적힌 주소에서 받아 거기 적힌 해시와 맞춘다.
#   2. 분석: 네트워크를 끄고(CARGO_NET_OFFLINE=true, 닿지 않는 프록시) 정답 도구를 돌린다.
#      - 정답 도구는 분석기를 빌드 스크립트를 돌리지 않고 절차 매크로 서버를 띄우지 않게 올린다(main.rs 의 LoadCargoConfig).
#      - 분석기가 부르는 cargo, rustc, rustup, 절차 매크로 서버는 모두 기록하는 껍데기다.
#        cargo 는 locate-project, metadata, config get, 판 묻기만, rustc 는 판과 타깃 정보 묻기(-vV, --print)만 진짜로 넘긴다.
#        그 밖의 것이 불리면 실패한다. 절차 매크로 서버 껍데기는 불리기만 해도 실패한다.
#      - cargo 는 저장소 밖 빈 폴더에서 돌린다. cargo 는 설정 파일을 지금 폴더에서 위로 올라가며 찾으므로 저장소의 .cargo/config.toml 을 읽지 않는다.
#        그 파일이 고른 컴파일러 감싸개, 링커, 실행기, 별칭이 불릴 길이 없다. RUSTC 와 RUSTC_WRAPPER 도 환경 변수로 못 박는다.
#      - rustup 을 거치지 않고 툴체인의 실행 파일을 바로 부른다. 저장소의 rust-toolchain(.toml)은 rustup 만 읽으므로 따를 길이 없다.
#      - Cargo.lock 은 저장소 밖 사본을 쓴다(CARGO_RESOLVER_LOCKFILE_PATH). Cargo.lock 이 없는 저장소에 cargo 가 새로 쓰지 않는다.
#   3. 확인: 껍데기가 막은 호출이 없는지, cargo 가 읽은 설정에 저장소의 것이 없는지, 저장소의 파일 목록(크기, 수정 시각, 체크섬)과
#      이 장비의 툴체인 목록이 앞뒤로 같은지 본다. 하나라도 어긋나면 실패한다.
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
repo=$(cd "$1" && pwd -P)
mkdir -p "$(dirname "$2")"
out=$(cd "$(dirname "$2")" && pwd -P)
name=$(basename "$2")
cache=${TRUTH_RUST_CACHE:-"$here/target/truth-rust"}
mkdir -p "$cache"
cache=$(cd "$cache" && pwd -P)
configs=${TRUTH_RUST_CONFIGS:-"aarch64-apple-darwin,test aarch64-apple-darwin,test,all-features x86_64-unknown-linux-gnu,test,all-features x86_64-pc-windows-msvc,test,all-features aarch64-apple-darwin"}
started=$(date +%s)

# 툴체인: rustup 의 기본 툴체인을 저장소 밖(/)에서 묻고, 그 뒤로는 그 폴더의 실행 파일만 바로 부른다.
rustup=$(command -v rustup || echo "$HOME/.cargo/bin/rustup")
real=$(cd / && RUSTUP_AUTO_INSTALL=0 "$rustup" which rustc)
real=${real%/bin/rustc}
version=$("$real/bin/rustc" -vV | sed -n 's/^release: //p')

run="$cache/run/$name.$$"
sysroot="$run/sysroot"
rm -rf "$run"
trap 'rm -rf "$run"' EXIT
mkdir -p "$run/home" "$run/tmp" "$run/neutral" "$run/path" "$sysroot/bin" "$sysroot/libexec" "$sysroot/lib/rustlib/src" \
  "$cache/locks" "$cache/cargo-home" "$cache/rust-src"

# 표준 라이브러리 소스. 툴체인에 깔지 않고 캐시에 푼다.
src="$cache/rust-src/rust-src-$version/rust-src/lib/rustlib/src/rust"
if [ ! -d "$src/library/core" ]; then
  field='/^\[pkg\.rust-src\.target\."\*"\]/ { on = 1; next } /^\[/ { on = 0 } on && $1 == key { gsub(/"/, "", $3); print $3 }'
  url=$(awk -v key=xz_url "$field" "$real/lib/rustlib/multirust-channel-manifest.toml")
  hash=$(awk -v key=xz_hash "$field" "$real/lib/rustlib/multirust-channel-manifest.toml")
  curl -fsSL -o "$cache/rust-src/rust-src-$version.tar.xz" "$url"
  echo "$hash  $cache/rust-src/rust-src-$version.tar.xz" | shasum -a 256 -c - > /dev/null
  tar -xJf "$cache/rust-src/rust-src-$version.tar.xz" -C "$cache/rust-src"
fi
ln -s "$src" "$sysroot/lib/rustlib/src/rust"

# 분석기에 건네는 sysroot. 실행 파일 자리에 껍데기를 둔다.
cat > "$sysroot/bin/cargo" <<'EOF'
#!/bin/sh
# 패키지와 타깃을 읽는 명령만 진짜 cargo 로 넘긴다. 받기 단계에서만 fetch 를 넘긴다.
sub='' manifest='' skip='' take=''
for arg in "$@"; do
  if [ -n "$take" ]; then manifest=$arg take=''; continue; fi
  if [ -n "$skip" ]; then skip=''; continue; fi
  case "$arg" in
    --manifest-path) take=1 ;;
    -Z|--config|--color|-C) [ -n "$sub" ] || skip=1 ;;
    -*) ;;
    *) [ -n "$sub" ] || sub=$arg ;;
  esac
done
label=${sub:-판 묻기}
case "$sub" in
  locate-project|metadata) ;;
  config) case " $* " in *" config get "*) ;; *) sub=refuse ;; esac ;;
  fetch) [ -n "${TRUTH_RUST_FETCH:-}" ] || sub=refuse ;;
  '') case "$*" in -V|--version|-vV) ;; *) sub=refuse ;; esac ;;
  # cargo rustc --print 는 컴파일러 설정을 묻는 호출이다. 넘기지 않고 실패로 답한다. 그러면 분석기는 rustc 에 바로 묻는다.
  rustc) case " $* " in *" --print "*) label='rustc --print 에 답하지 않음' ;; *) sub=refuse ;; esac ;;
  *) sub=refuse ;;
esac
echo "cargo[$label] $* (폴더 $PWD)" >> "$TRUTH_RUST_LOG"
if [ "$sub" = refuse ]; then echo "cargo $*" >> "$TRUTH_RUST_REFUSED"; exit 1; fi
if [ "$sub" = rustc ]; then exit 1; fi
# 저장소 밖 빈 폴더에서 돌린다. 표준 라이브러리 소스의 Cargo.toml 만 제 폴더에서 돌려 딸린 설정(vendor 폴더)을 읽게 한다.
case "$manifest" in
  "$TRUTH_RUST_SRC"/*) cd "$(dirname "$manifest")" ;;
  *) cd "$TRUTH_RUST_NEUTRAL" ;;
esac
if [ -n "$manifest" ] && [ "$sub" != locate-project ]; then
  root=$("$TRUTH_RUST_REAL/bin/cargo" locate-project --workspace --manifest-path "$manifest" --message-format plain 2> /dev/null) || root=$manifest
  dir=$(dirname "$root")
  lock="$TRUTH_RUST_LOCKS/$(printf %s "$dir" | tr / _)"
  mkdir -p "$lock"
  # 저장소의 Cargo.lock 은 받을 때마다 새로 베낀다. 없는 저장소는 처음 받을 때 cargo 가 사본 자리에 만든 것을 계속 쓴다.
  if [ -e "$dir/Cargo.lock" ] && { [ -n "${TRUTH_RUST_FETCH:-}" ] || [ ! -e "$lock/Cargo.lock" ]; }; then
    cp "$dir/Cargo.lock" "$lock/Cargo.lock"
  fi
  CARGO_RESOLVER_LOCKFILE_PATH="$lock/Cargo.lock"
  export CARGO_RESOLVER_LOCKFILE_PATH
fi
exec "$TRUTH_RUST_REAL/bin/cargo" "$@"
EOF
cat > "$sysroot/bin/rustc" <<'EOF'
#!/bin/sh
# 판과 타깃 정보를 묻는 호출만 진짜 rustc 로 넘긴다. 소스 파일을 받았거나 묻는 것이 없으면 실패한다.
echo "rustc $* (폴더 $PWD)" >> "$TRUTH_RUST_LOG"
ask=''
for arg in "$@"; do
  case "$arg" in
    -vV|-V|--version|--print|--print=*) ask=1 ;;
    *.rs) ask=''; break ;;
  esac
done
if [ -z "$ask" ]; then echo "rustc $*" >> "$TRUTH_RUST_REFUSED"; exit 1; fi
cd "$TRUTH_RUST_NEUTRAL"
exec "$TRUTH_RUST_REAL/bin/rustc" "$@"
EOF
cat > "$sysroot/libexec/rust-analyzer-proc-macro-srv" <<'EOF'
#!/bin/sh
# 절차 매크로 서버는 띄우지 않는다. 불리면 실패한다.
echo "rust-analyzer-proc-macro-srv $*" >> "$TRUTH_RUST_REFUSED"
exit 1
EOF
cat > "$run/path/rustup" <<'EOF'
#!/bin/sh
# 분석기는 cargo 의 자리를 rustup 에 묻는다(which). 껍데기의 자리를 답한다. 툴체인이나 구성 요소를 깔려는 명령은 실패한다.
echo "rustup $* (폴더 $PWD)" >> "$TRUTH_RUST_LOG"
if [ "$#" = 2 ] && [ "$1" = which ]; then echo "$TRUTH_RUST_SYSROOT/bin/$2"; exit 0; fi
echo "rustup $*" >> "$TRUTH_RUST_REFUSED"
exit 1
EOF
chmod +x "$sysroot/bin/cargo" "$sysroot/bin/rustc" "$sysroot/libexec/rust-analyzer-proc-macro-srv" "$run/path/rustup"
ln -s "$sysroot/bin/cargo" "$sysroot/bin/rustc" "$run/path/"

# 껍데기만 보이는 환경. 진짜 홈 폴더와 진짜 CARGO_HOME 은 보이지 않는다.
guarded() {
  env -i HOME="$run/home" TMPDIR="$run/tmp" PATH="$run/path:/usr/bin:/bin" \
    CARGO_HOME="$cache/cargo-home" CARGO_TARGET_DIR="$run/target" CARGO_CACHE_RUSTC_INFO=0 \
    CARGO="$sysroot/bin/cargo" RUSTC="$sysroot/bin/rustc" RUSTC_WRAPPER= RUSTC_WORKSPACE_WRAPPER= \
    RUSTUP_TOOLCHAIN="$(basename "$real")" RUSTUP_AUTO_INSTALL=0 \
    TRUTH_RUST_LOG="$run/cargo.log" TRUTH_RUST_REFUSED="$run/refused" TRUTH_RUST_NEUTRAL="$run/neutral" \
    TRUTH_RUST_REAL="$real" TRUTH_RUST_LOCKS="$cache/locks" TRUTH_RUST_SRC="$sysroot/lib/rustlib/src/rust" \
    TRUTH_RUST_SYSROOT="$sysroot" "$@"
}
listing() { (cd "$repo" && find . -exec ls -ldn {} + && find . -type f -exec cksum {} +) | sort; }
toolchains() { ls "$real/.." "$real/lib/rustlib"; }
listing > "$run/before"
toolchains > "$run/host-before"
: > "$run/refused"
: > "$run/stamp"

# 정답 도구를 짓는다. 우리 코드와 분석기 크레이트뿐이다.
(cd "$run/neutral" && env -i HOME="$run/home" PATH="$real/bin:/usr/bin:/bin" CARGO_HOME="$cache/cargo-home" \
  CARGO_TARGET_DIR="$cache/target" DYLD_FALLBACK_LIBRARY_PATH="$real/lib" \
  "$real/bin/cargo" build --release --locked --quiet --manifest-path "$here/measure/truth-rust/Cargo.toml")

# 1. 받기. Cargo.toml 마다 워크스페이스의 루트를 묻고, 루트마다 한 번 받는다.
echo "# 받기" >> "$run/cargo.log"
find "$repo" -name '.?*' -prune -o -name Cargo.toml -print | sort | while read -r manifest; do
  guarded "$sysroot/bin/cargo" locate-project --workspace --manifest-path "$manifest" --message-format plain 2> /dev/null \
    || echo "  워크스페이스를 찾지 못함: ${manifest#"$repo"/}" >&2
done | sort -u | while read -r root; do
  guarded env TRUTH_RUST_FETCH=1 "$sysroot/bin/cargo" fetch --quiet --manifest-path "$root" 2> "$run/fetch.err" \
    || echo "  받지 못함: ${root#"$repo"/}: $(grep -m 1 . "$run/fetch.err")" >&2
done

# 2. 분석.
echo "# 분석" >> "$run/cargo.log"
status=0
guarded env CARGO_NET_OFFLINE=true HTTP_PROXY=http://127.0.0.1:9 HTTPS_PROXY=http://127.0.0.1:9 ALL_PROXY=http://127.0.0.1:9 \
  "$cache/target/release/truth-rust" "$repo" "$out/$name" "$sysroot" "$configs" || status=$?

# 3. 확인.
echo "# 확인" >> "$run/cargo.log"
# 분석기가 하듯 저장소 폴더에서 cargo 에 설정을 묻는다. 껍데기가 저장소 밖으로 옮기므로 저장소의 설정은 나오지 않아야 한다.
(cd "$repo" && guarded env RUSTC_BOOTSTRAP=1 "$sysroot/bin/cargo" -Z unstable-options config get --format toml --show-origin) > "$run/config" 2> /dev/null || :
cp "$run/cargo.log" "$out/$name.cargo.log"
if [ -s "$run/refused" ]; then echo "분석 중에 막은 호출이 있다:" >&2; cat "$run/refused" >&2; exit 1; fi
if grep -qF "$repo" "$run/config"; then echo "cargo 가 저장소의 설정을 읽었다:" >&2; grep -F "$repo" "$run/config" >&2; exit 1; fi
listing > "$run/after"
if ! cmp -s "$run/before" "$run/after"; then echo "저장소가 바뀌었다:" >&2; diff "$run/before" "$run/after" >&2 || :; exit 1; fi
if [ -n "$(find "$repo" -newer "$run/stamp" | head -n 1)" ]; then echo "저장소에 새로 쓰인 것이 있다:" >&2; find "$repo" -newer "$run/stamp" >&2; exit 1; fi
toolchains > "$run/host-after"
if ! cmp -s "$run/host-before" "$run/host-after"; then echo "이 장비의 툴체인이 바뀌었다:" >&2; diff "$run/host-before" "$run/host-after" >&2 || :; exit 1; fi
chosen=$(cd "$repo" && find . -name .git -prune -o \( -name 'rust-toolchain*' -o -path '*/.cargo/config*' \) -print | sort | tr '\n' ' ')
echo "  부른 명령: $(sed -n 's/^\([a-z]*\)\(\[[^]]*\]\)\{0,1\} .*/\1\2/p' "$run/cargo.log" | sort | uniq -c | sed 's/^ *\([0-9]*\) \(.*\)/\2 \1번/' | paste -sd, - | sed 's/,/, /g'). 막은 호출 0" >&2
echo "  툴체인 $(basename "$real")(rustc $version)의 실행 파일을 바로 부름. 저장소의 설정 파일은 따르지 않음: ${chosen:-없음}" >&2
echo "  cargo 가 읽은 설정 $(grep -c . "$run/config" || :)줄에 저장소의 것 0. 저장소의 파일 $(grep -c . "$run/before")줄(크기, 시각, 체크섬)이 앞뒤로 같음" >&2
echo "  $name: $(($(date +%s) - started))초" >&2
exit $status
