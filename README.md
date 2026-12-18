# galpi

코드의 갈피를 잡아 주는 도구. AI 코딩 에이전트(Claude Code, Codex, Cursor 등)가 파일을 하나씩 뒤지는 대신, 미리 만들어 둔 코드 그래프에 물어 필요한 코드만 받게 한다. 에이전트와는 MCP 로 연결한다.

## 지금 상태

엔진 최소판과 설치기가 있다. TypeScript, JavaScript, Python 을 색인하고, MCP 로 질의 하나에 답한다. 이름으로 심볼을 찾아 그 소스와 호출하는 곳을 주는 질의다. 답은 짧은 글이고, 호출하는 곳마다 호출한 줄을 같이 준다. Java 는 읽고 import 를 풀지만 호출은 아직 잇지 않는다. 설치 명령 한 줄이 실행 파일을 받아 Claude Code 와 Codex 에 서버를 등록한다. 배포 파일은 아직 올리지 않았다. 이름 galpi 는 임시이고 첫 공개 배포 전에 확정한다.

엔진을 만들기 전에 넘어야 할 관문 셋(TypeScript import 품질, Python import 품질, 수정 뒤 반영 시간)을 시제품으로 쟀고 모두 통과했다. 엔진 최소판도 두 언어에서 자기 관문을 통과했다. 잰 범위와 재지 않은 것은 각 문서에 있다.

## 설치

색인할 저장소 폴더에서 한 줄을 돌린다. macOS 와 Linux 다.

```sh
curl -fsSL https://raw.githubusercontent.com/OWNER/galpi/main/install.sh | sh
```

- `OWNER` 는 자리표시다. 저장소를 공개하고 첫 배포 파일을 올리기 전에는 이 주소가 없다. 그때까지는 아래 "직접 빌드해 쓰기"로 쓴다.
- 이 장비에 맞는 실행 파일을 받아 체크섬을 확인하고 `~/.local/bin` 에 둔다. 관리자 권한을 쓰지 않는다.
- 이 장비에서 찾은 에이전트의 사용자 설정에 MCP 서버 `galpi` 를 등록한다. Claude Code 와 Codex 다.
    - 설정 파일에서 그 등록 하나만 바꾼다. 다른 내용은 바이트까지 그대로 두고, 원본을 옆에 `<파일>.galpi-backup` 으로 남긴다.
    - Cursor 와 Gemini CLI 의 설정도 쓰지만, 그 에이전트가 이 등록으로 서버를 띄우는지는 확인하지 못했다.
- 지금 폴더가 git 저장소 안이면 색인을 만들고, 등록한 명령으로 서버를 띄워 첫 질의까지 해 본다. 실패하면 설치를 실패로 알린다.
- 에이전트를 다시 시작하면 서버가 뜬다. 빼려면 `galpi uninstall` 이다.
- 잰 시간과 시험은 `docs/installer.md` 에 있다.

## 직접 빌드해 쓰기

Rust 도구(cargo)와 git 이 있어야 한다.

```sh
cargo build --release
cd <색인할 저장소>
<galpi 폴더>/target/release/galpi install          # 에이전트에 등록하고 색인과 첫 질의까지 해 본다
<galpi 폴더>/target/release/galpi index            # 색인을 만든다. 색인 파일은 .galpi/ 에 생긴다
<galpi 폴더>/target/release/galpi find <이름>      # 이름으로 심볼을 찾아 소스와 호출하는 곳을 본다
<galpi 폴더>/target/release/galpi find --file <경로>  # 그 파일의 정의 목록을 본다
<galpi 폴더>/target/release/galpi serve            # MCP 서버. 에이전트가 이 명령으로 띄운다
```

- 서버는 띄워진 폴더가 든 git worktree 하나에 묶인다. 다른 폴더를 보게 하려면 `--root <폴더>` 를 준다.
- 색인은 worktree 마다 따로다. 새 worktree 는 같은 저장소의 다른 worktree 의 색인을 옮겨 와 시작하고 자기 파일로 맞춘다. 맞추는 동안 온 질의에는 준비 중이라고 답한다(`docs/design.md` 4절).
- 서버는 파일 변경을 지켜보며 색인을 맞춘다. `index` 를 따로 돌리지 않아도 된다.
- 질의의 인자와 답의 꼴은 `docs/engine.md` 2절에 있다. 이름은 `주인.이름` 으로 적을 수 있고, 없는 이름을 물으면 비슷한 이름을 준다.

## 노리는 것

1. Node 없이 실행 파일 하나로 설치하고 쓴다.
2. 업계 주력 언어를 지원한다. TypeScript 와 Python 부터 시작한다.
3. 여러 번 주고받으며 코드를 고치는 작업에서 도구 때문에 비용이 늘지 않는다.

셋 모두 아직 재지 않은 목표다. 잰 결과는 `docs/` 에 적는다.

## 문서

| 문서 | 내용 |
| --- | --- |
| `docs/background.md` | 왜 만드는가, 같은 종류의 도구, 근거로 쓴 사실 |
| `docs/decisions.md` | 정한 것과 그 이유, 뒤집히는 조건 |
| `docs/design.md` | 만들 때 지킬 계약 |
| `docs/roadmap.md` | 단계와 단계마다 통과할 관문 |
| `docs/experiment.md` | 공개 비교 실험 설계와 말할 수 있는 범위 |
| `docs/prototype-import.md` | 시제품 1: TypeScript import 해석 품질 측정 |
| `docs/prototype-python.md` | 시제품 1b: Python import 해석 품질 측정 |
| `docs/prototype-refresh.md` | 시제품 2: 파일 하나 수정 뒤 반영 시간 측정 |
| `docs/engine.md` | 엔진 최소판: 만든 것, 관문 시험, 잰 값 |
| `docs/engine-python.md` | 엔진의 Python: 만든 것, 시험, 잰 값 |
| `docs/engine-go.md` | 엔진의 Go: 메서드 호출을 더 이은 것까지 만든 것, 시험, 잰 값, 호출을 잇는 구조, 아무렇게나 한 수정 시험, 다른 도구와 견준 것 |
| `docs/installer.md` | 설치기: 한 줄 설치, 에이전트 등록, 시험, 잰 값 |

## 폴더

- `src/` 는 엔진이고 `rules/` 는 언어별 규칙 파일이다.
- `tests/` 는 관문 시험이다. `cargo test` 로 돈다.
- `measure/` 는 엔진의 품질과 시간, 설치를 재는 장치다.
- `install.sh` 는 한 줄 설치가 받아 돌리는 스크립트다. `.github/workflows/release.yml` 이 배포 파일을 만든다.
- `prototypes/` 는 관문을 재려고 만든 버리는 코드다. 엔진으로 옮기지 않는다.
- `.corpus/` 는 측정에 쓰는 공개 저장소를 내려받는 자리다. 저장소에 올리지 않는다.
