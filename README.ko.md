[English](README.md) | 한국어

<div align="center">

<img src="assets/logo.svg" alt="galpi" width="112">

# galpi

### 이름만 물어봐도 소스 코드와 호출하는 곳을 찾아 주는 코드 그래프 MCP 서버

AI 코딩 에이전트가 파일을 하나씩 열어 보는 대신, 미리 만들어 둔 코드 그래프에서 필요한 코드를 찾는다.<br>
호출하는 곳마다 호출한 줄을 함께 보여 주고, 그 연결이 확정인지 미확정인지도 알려 준다.

**실행 파일 하나, MCP stdio, 색인은 로컬 SQLite, worktree 마다 따로**

<p>
<a href="https://github.com/beenchangseo/galpi/actions/workflows/test.yml"><img src="https://github.com/beenchangseo/galpi/actions/workflows/test.yml/badge.svg" alt="test"></a>
<a href="#라이선스"><img src="https://img.shields.io/badge/license-MIT_OR_Apache--2.0-blue" alt="license MIT OR Apache-2.0"></a>
<a href="https://github.com/beenchangseo/galpi/releases/latest"><img src="https://img.shields.io/github/v/release/beenchangseo/galpi" alt="latest release"></a>
<br>
<img src="https://img.shields.io/badge/macOS-arm64_|_x86__64-black" alt="macOS arm64 | x86_64">
<img src="https://img.shields.io/badge/Linux_musl-arm64_|_x86__64-black" alt="Linux musl arm64 | x86_64">
<img src="https://img.shields.io/badge/Windows-미지원-lightgrey" alt="Windows 미지원">
<br>
<img src="https://img.shields.io/badge/TypeScript_|_JavaScript-연결-3178c6" alt="TypeScript | JavaScript 연결">
<img src="https://img.shields.io/badge/Python-연결-3776ab" alt="Python 연결">
<img src="https://img.shields.io/badge/Go-연결-00add8" alt="Go 연결">
<img src="https://img.shields.io/badge/Java-연결-b07219" alt="Java 연결">
<img src="https://img.shields.io/badge/Rust-시작_전-lightgrey" alt="Rust 시작 전">
</p>

</div>

## 목차

- [빠른 시작](#빠른-시작)
- [왜 만드는가](#왜-만드는가)
- [핵심 기능](#핵심-기능)
- [지원 언어](#지원-언어)
- [동작 방식](#동작-방식)
- [명령과 설정](#명령과-설정)
- [문제 해결](#문제-해결)
- [개발](#개발)
- [기여](#기여)
- [라이선스](#라이선스)

---

## 빠른 시작

```sh
cd <색인할 저장소>   # git worktree 안이어야 색인과 첫 질의까지 한다
curl -fsSL https://raw.githubusercontent.com/beenchangseo/galpi/main/install.sh | sh
```

<sub>macOS 와 Linux, arm64 와 x86_64 다. 관리자 권한을 쓰지 않는다.<br>
`curl` 이나 `wget`, `tar`, `shasum` 이나 `sha256sum` 이 있어야 한다.</sub>

설치가 하는 일은 셋이다.

1. **받기**: 이 장비에 맞는 실행 파일을 받아 `~/.local/bin/galpi` 에 둔다.
    - 받은 파일의 SHA-256 을 먼저 확인한다.
2. **등록**: 찾은 에이전트의 사용자 설정에 MCP 서버 `galpi` 를 등록한다.
    - 설정 파일에서 그 등록 하나만 바꾼다.
    - 원본은 이름 뒤에 `.galpi-backup` 을 붙여 옆에 남긴다.
3. **확인**: 색인을 만들고 `find_symbol` 첫 질의까지 해 본다.
    - 색인은 `.galpi/index.sqlite` 에 만든다.
    - 질의는 등록한 명령으로 서버를 띄워서 한다. 에이전트가 띄우는 방식과 같다.
    - 질의가 실패하면 그 에이전트를 실패로 알린다.

에이전트를 다시 시작하면 서버가 뜬다.

```text
galpi: indexed <worktree 폴더> (2 files) in <n> ms
galpi: first query through each registered command: find_symbol `greet`
galpi: restart running agents to load the server (that time is not part of the install)
claude: registered
codex: registered
cursor: not found
gemini: not found
```

<sub>파일 둘짜리 저장소에서 `galpi install` 을 빈 홈 폴더로 돌린 출력이다(2026-12-18).<br>
`<n> ms` 는 걸린 시간 자리다.<br>
`not found` 는 그 에이전트의 설정이 이 장비에 없다는 뜻이다. 실패가 아니다.</sub>

에이전트는 `find_symbol` 로 묻는다. 같은 질의를 명령줄에서도 할 수 있다.

```sh
galpi find <이름>          # 이름으로 심볼을 찾아 소스와 호출하는 곳을 본다
galpi find --file <경로>   # 그 파일의 정의 목록을 본다
galpi index                # 색인을 디스크와 맞춘다. 서버가 떠 있으면 돌리지 않아도 된다
```

### 직접 빌드해 쓰기

Rust 도구(cargo)와 git 이 있어야 한다.

```sh
git clone https://github.com/beenchangseo/galpi
cd galpi && cargo build --release            # target/release/galpi 가 생긴다
cd <색인할 저장소>
<galpi 폴더>/target/release/galpi install    # 에이전트에 등록하고 색인과 첫 질의까지 해 본다
<galpi 폴더>/target/release/galpi find <이름>  # 이름으로 심볼을 찾아 소스와 호출하는 곳을 본다
```

<details>
<summary><strong>에이전트 설정을 손으로 적기</strong></summary>

`galpi install` 이 적는 내용이다.<br>
명령은 실행 파일의 절대 경로이고 인자는 `serve` 다.

Claude Code, `~/.claude.json`

```json
{
  "mcpServers": {
    "galpi": {
      "type": "stdio",
      "command": "<절대 경로>/galpi",
      "args": ["serve"]
    }
  }
}
```

Codex, `~/.codex/config.toml`

```toml
[mcp_servers.galpi]
command = "<절대 경로>/galpi"
args = ["serve"]
```

<sub>사용자 설정에 한 번만 등록한다.<br>
서버는 띄워진 폴더가 든 git worktree 를 스스로 찾는다.</sub>

</details>

<details>
<summary><strong>설치 스크립트의 환경 변수와 제거</strong></summary>

| 환경 변수 | 뜻 | 기본값 |
| --- | --- | --- |
| `GALPI_VERSION` | 받을 릴리스 태그 | 가장 새 릴리스 |
| `GALPI_BIN_DIR` | 실행 파일을 둘 폴더 | `$HOME/.local/bin` |
| `GALPI_BASE_URL` | 배포 파일이 있는 자리 | 이 저장소의 GitHub 릴리스 |

```sh
galpi uninstall                    # 에이전트 설정에서 galpi 등록만 뺀다
galpi uninstall --agent codex      # 고른 에이전트만
```

<sub>`uninstall` 은 실행 파일, 색인(`.galpi/`), 보관한 원본(`*.galpi-backup`)을 지우지 않는다.<br>
보관한 원본에는 원본에 있던 토큰도 그대로 들어 있다.</sub>

</details>

<details>
<summary><strong>Claude Code 플러그인</strong></summary>

한 줄 설치가 이미 Claude Code 에 galpi 를 등록한다. 플러그인은 플러그인 마켓으로 등록하는 다른 길이다.

```sh
claude plugin marketplace add beenchangseo/galpi
claude plugin install galpi@galpi
```

- 플러그인에는 실행 파일이 없다. `galpi serve` 를 띄우므로 `galpi` 가 `PATH` 에 있어야 한다.
- 둘 가운데 하나만 쓴다. `galpi install` 이 이미 Claude Code 에 등록했으면 플러그인을 더하기 전에 `galpi uninstall --agent claude` 를 돌린다.
- Codex, Cursor, Gemini CLI 는 `galpi install` 이 등록한다.

</details>

---

## 왜 만드는가

에이전트는 "이 함수를 누가 부르나"를 보통 이름으로 글자를 찾고 파일을 열어 알아낸다.<br>
galpi 는 그 답을 미리 만든 그래프에서 읽어 준다.

| | 파일 도구로 찾을 때 | galpi 가 답할 때 |
| --- | --- | --- |
| **호출하는 곳** | 이름으로 글자를 찾는다.<br>같은 이름의 다른 정의가 섞인다. | 정의까지 이은 것만 `confirmed` 다.<br>못 가린 것은 `unconfirmed` 와 후보다. |
| **읽는 양** | 찾은 파일을 하나씩 연다. | 소스와 호출한 줄을 한 답에 같이 준다.<br>한도를 넘으면 `cursor` 로 미룬다. |
| **수정 뒤** | 다시 찾는다. | 고친 파일만 다시 읽는다.<br>못 반영한 변경은 `refreshing:` 으로 알려 준다. |
| **여러 worktree** | 폴더마다 다시 찾는다. | 색인이 worktree 마다 따로다.<br>답 첫 줄에 어느 시점인지 적는다. |

> **비용은 아직 말하지 않는다.**
> - galpi 가 에이전트의 비용을 낮추는지는 재지 않았다.
> - 비교 실험은 장치만 만들었고 작은 시험 실행만 돌렸다(2026-12-14).
>     - Claude Code 2.1.346, `claude-sonnet-5-5`, SWE-bench Verified 과제다.
>     - 지시문에 도구 이야기가 없으면 그래프 도구를 붙인 16세션 가운데 부른 세션이 없었다.
>     - 한 문장을 덧붙이면 그래프 도구를 붙인 세션이 모두 불렀다(24세션).
>     - 과제 둘에 세 번씩으로는 비용과 통과율을 견줄 수 없다.
> - 본 실험은 목표 언어 다섯을 모두 넣은 뒤에 돌린다.

### 잰 값: 정답과 견준 연결

| 잰 것 | TypeScript<br>JavaScript | Python | Go | Java |
| --- | ---: | ---: | ---: | ---: |
| 정답으로 삼은 것 | TypeScript 컴파일러 | pyright | `go/types` | `javac` |
| 공개 저장소 | 6개 | 7개 | 6개 | 4개 |
| import, 잘못된 연결 | 최대 0.64% | 0.00~0.25% | 0.00% | 0.00% |
| import, 빠진 연결 | 최대 0.11% | 0.00~0.50% | 0.00% | 0.00% |
| 이름만으로 부른 호출 `f()`, 잘못된 연결 | 최대 0.80% | 최대 0.29% | 0.00% | 최대 0.29% |
| 이름만으로 부른 호출 `f()`, 빠진 연결 | 최대 1.55% | 최대 0.59% | 0.00% | 최대 22.84% |

<sub>2026-12-11~19 에 [지원 언어](#지원-언어)에 적은 공개 저장소에서 쟀다.<br>
import 의 출시 기준은 잘못된 연결 1% 이하, 빠진 연결 2% 이하다.<br>
Go 는 두 쪽이 모두 읽은 파일만 견줘서 etcd 의 심볼릭 링크 11개가 빠진다.<br>
그 링크를 빠진 것으로 세면 etcd 의 import 빠진 연결은 0.76% 다.<br>
Java 는 정답이 라이브러리의 타입을 모르는 petclinic 과 commons-lang 을 뺐다.<br>
Java 는 정답이 풀지 못한 netty 의 import 99개도 뺐다.<br>
그것을 잘못된 것으로 세면 netty 의 import 잘못된 연결은 0.54% 다.<br>
Java 의 이름만으로 부른 호출 잘못된 연결은 정답이 풀지 못한 자리의 확정 연결 117개를 센 값이다.<br>
그것을 빼면 Java 의 이름만으로 부른 호출 잘못된 연결은 0.00% 다.<br>
이 0.00% 에는 정답이 저장소 밖으로 푼 netty 의 확정 연결 2개가 들어 있다. 0.01% 아래다.</sub>

### 잰 값: 다른 도구와 견준 호출 연결

호출의 갈래를 모두 합친 빠진 연결과 잘못된 연결이다. 저장소에 걸친 범위로 적는다.

| 언어 (저장소 수) | galpi | CodeGraph<br>1.6.7 | Gortex<br>v0.64.13 | Madar<br>0.33.1 |
| --- | --- | --- | --- | --- |
| TypeScript (6) | 0.00–10.56%<br>0.00–0.07% | 0.00–16.11%<br>0.00–6.63% | 6.29–29.40%<br>0.60–20.27% | 14.72–84.59%<br>0.34–2.68% |
| Python (6) | 0.97–16.35%<br>0.00–0.35% | 5.59–29.48%<br>0.53–3.41% | 15.86–57.60%<br>10.67–21.78% | 67.17–83.94%<br>3.81–8.87% |
| Go (6) | 0.19–2.42%<br>0.00% | 2.99–10.72%<br>0.38–3.10% | 3.55–33.91%<br>7.86–28.16% | 24.67–57.74%<br>1.71–7.50% |
| Java (4) | 6.03–20.69%<br>0.00–0.07% | 9.41–18.43%<br>3.00–6.71% | 23.17–47.30%<br>23.58–26.75% | 85.48–95.11%<br>11.21–53.26% |

<sub>윗줄이 빠진 연결, 아랫줄이 잘못된 연결이다. 연결 하나는 "파일 F 가 정의 D 를 부른다"다.<br>
TypeScript 는 nest, immich, outline, vue-core, vscode, shadcn-admin 에서 TypeScript 6.0.3 의 답과 견줬다(2026-12-12).<br>
Gortex 와 Madar 는 vscode 값이 없다.<br>
Python 은 flask, pytest, fastapi, sqlalchemy, django, langchain 에서 pyright 1.1.414 의 답과 견줬다(2026-12-13).<br>
Go 는 cobra, gin, caddy, hugo, etcd, prometheus 에서 `go/types` 의 답과 견줬다(다른 도구 2026-12-16, galpi 2026-12-17).<br>
Java 는 gson, junit, rxjava, netty 에서 JDK 21 의 `javac` 답과 견줬다(2026-12-18~19).<br>
galpi 는 확정한 연결만 세므로 미확정으로 답한 호출은 빠진 연결이 된다.<br>
도구는 모두 기본 설정이고, Gortex 는 언어 서버 없는 구성이다.<br>
의존성은 설치하지 않았다.<br>
이 저장소가 잰 값이다. 도구를 만든 쪽이 확인한 값이 아니다.</sub>

### 잰 값: 색인과 갱신

| 저장소 (파일 수) | 잰 것 | galpi | CodeGraph<br>1.6.7 | Gortex<br>v0.64.13 | Madar<br>0.33.1 |
| --- | --- | ---: | ---: | ---: | ---: |
| outline (2,560) | 처음 색인 (ms) | 2,665 | 5,939 | 25,382 | 14,393 |
| | 최대 메모리 (MB) | 43.1 | 1,629 | 3,494 | 2,387 |
| | 색인 크기 (MB) | 17.5 | 119 | 726 | 69.5 |
| | 수정 반영 (ms) | 69.0 | 1,124 | 221 | 18,456 |
| vscode (16,907) | 처음 색인 (ms) | 49,454 | 187,876 | 900초 한도 초과 | 실패 (SIGABRT) |
| | 최대 메모리 (MB) | 290 | 7,760 | - | - |
| | 색인 크기 (MB) | 406 | 2,577 | - | - |
| | 수정 반영 (ms) | 68.4 | 32,352 | - | - |
| netty (3,686) | 처음 색인 (ms) | 6,650 | 11,590 | 117,169 | 9,177 |
| | 최대 메모리 (MB) | 253 | 2,415 | 4,373 | 2,084 |
| | 색인 크기 (MB) | 53.3 | 345 | 1,880 | 104 |
| | 수정 반영 (ms) | 85.3 | 1,888 | 221 | 재지 못함 |

<sub>공개 저장소 outline 과 vscode(TypeScript), netty(Java)에서 낸 중앙값이다.<br>
Apple M4, 메모리 24GB, macOS 15.6 에서 2026-12-12~13 에 쟀고, galpi 는 2026-12-13 의 엔진이다.<br>
netty 는 다른 도구를 2026-12-18 에, galpi 를 2026-12-19 에 같은 기계에서 쟀다.<br>
netty 에서 Madar 의 수정 반영은 재지 못했다. 질의가 한도 안에 답하지 않았다.<br>
다른 Java 저장소 다섯 가운데 commons-lang(2.1초 대 3.9초)과 junit(3.6초 대 5.2초)에서는 Madar 의 처음 색인이 galpi 보다 빨랐다.<br>
도구는 모두 기본 설정이고, Gortex 는 언어 서버 없는 구성이다.<br>
수정 반영은 띄운 서버에서 쟀다.<br>
이 저장소가 잰 값이다. 도구를 만든 쪽이 확인한 값이 아니다.<br>
재는 스크립트는 `measure/` 에 있다(이 표는 `measure/perf.sh`, 위 표는 `measure/others.sh`).</sub>

> **말하지 않는 것**
> - 대상을 거쳐 부른 호출(`a.f()`)은 대상의 타입을 소스에서 읽을 때만 확정한다.
>     - 나머지는 미확정으로 답하고, 이름이 같은 정의를 모두 후보로 준다.
>     - 큰 저장소에서는 후보가 많다.
> - 답이 더 작다고 말하지 않는다.
>     - 이름 20개의 합계는 CodeGraph 1.6.7 의 `codegraph_explore` 답보다 작았다(2026-12-14).
>     - 이름별로는 12개에서 galpi 의 기본 답이 더 컸다.
>     - 그 뒤 답의 형식이 바뀌었고 다시 재지 않았다.
> - 잰 장비는 macOS 의 Apple M4 한 대다.
>     - Linux 는 컨테이너에서 시험과 설치만 돌렸다.
>     - CI 는 Ubuntu 24.04 와 macOS 15 에서 시험을 돌리게 해 두었다.
>     - x86_64 와 Windows 는 재지 않았다.

---

## 핵심 기능

| 기능 | 동작 |
| --- | --- |
| **질의 하나** | MCP 도구는 `find_symbol` 하나다. 읽기 전용으로 표시한다.<br>이름이나 `주인.이름` 을 받아 소스와 호출하는 곳을 한 답에 준다. |
| **확정과 미확정** | import, 범위, 적힌 타입으로 정의까지 이은 호출만 `confirmed` 다.<br>나머지는 `unconfirmed:` 아래에 후보 정의(10개까지)와 함께 준다. |
| **호출한 줄** | 호출하는 곳마다 줄 번호, 부른 함수, 호출한 줄을 보여 준다.<br>색인 뒤에 바뀐 파일은 줄 대신 `(changed since indexed)` 로 적는다. |
| **분량 한도** | 답은 기본 60줄이다. 답의 모든 줄을 센다.<br>첫 페이지에는 확정 호출 한 곳의 자리를 소스보다 먼저 잡는다.<br>넘친 것은 버리지 않고 `cursor` 로 이어 받는다. |
| **그래프 시점** | 모든 답의 첫 줄에 worktree 와 그래프 시점을 적는다.<br>시점이 다른 `cursor` 에는 `revision_changed` 오류를 준다. |
| **worktree 격리** | 서버 하나는 git worktree 하나에 묶인다. 색인도 따로다.<br>새 worktree 는 옆 worktree 의 색인을 옮겨 와 시작한다.<br>자기 파일로 맞추기 전에는 `not_ready` 오류로 답한다. |
| **파일 감시 갱신** | 서버가 파일 변경을 지켜보며 고친 파일만 다시 읽는다.<br>반영하지 못한 변경은 답에 `refreshing:` 으로 적는다.<br>`galpi index` 를 따로 돌리지 않아도 된다. |
| **이름을 몰라도** | 없는 이름에는 `similar names:` 를 준다.<br>4개 파일까지에 있는 이름은 파일마다 답한다.<br>그보다 많은 파일에 있는 이름에는 정의 목록을 준다.<br>`file` 만 주면 그 파일의 정의 목록을 준다. |
| **설정을 건드리는 범위** | 설치기는 에이전트 설정에서 `galpi` 등록 하나만 바꾼다.<br>다른 내용은 바이트까지 그대로 둔다.<br>원본은 `.galpi-backup` 을 붙여 옆에 남긴다. |
| **언어 규칙은 파일로** | 언어마다 다른 규칙은 `rules/*.scm` 에 있다.<br>언어 하나는 `src/lang.rs` 의 표 한 줄이다. |

---

## 지원 언어

| 언어 | 확장자 | 읽기 | import<br>연결 | 호출<br>연결 | 갱신 | 상태 |
| --- | --- | :-: | :-: | :-: | :-: | --- |
| TypeScript<br>JavaScript | `.ts` `.mts` `.cts` `.tsx`<br>`.js` `.jsx` `.mjs` `.cjs` | O | O | O | O | 걸음을 다 했다 |
| Python | `.py` | O | O | O | O | 걸음을 다 했다 |
| Go | `.go` | O | O | O | O | 걸음을 다 했다 |
| Java | `.java` | O | O | O | O | 걸음을 다 했다 |
| Rust | - | - | - | - | - | 엔진에 없다 |

<sub>읽기는 정의와 호출하는 곳을 읽는 것이고, 갱신은 고친 파일을 다시 읽는 것이다.</sub>

| 언어 | 정답을 내는 도구 | 공개 저장소 | 엔진과 대조한 것 |
| --- | --- | ---: | --- |
| TypeScript<br>JavaScript | TypeScript 컴파일러 | 6 | import 연결, 호출 연결 |
| Python | pyright | 7 | import 연결, 호출 연결 |
| Go | `go/types` | 6 | 읽기, import 연결, 호출 연결 |
| Java | `javac` | 6 | 읽기, import 연결, 호출 연결 |
| Rust | rust-analyzer | 6 | 아직 없다 |

<sub>저장소는 공개 저장소다. 대조한 것은 엔진을 정답과 견준 범위다.<br>
저장소와 커밋은 `measure/corpus/` 에 있다.</sub>

- 첫 공개 배포가 다루기로 한 언어는 이 다섯이다.
- 더하는 차례는 Go, Java, Rust 다.
- 언어마다 공식 도구로 정답을 먼저 만든다.
- 엔진을 그 정답과 대조한 뒤에 언어를 넣는다.
- 잰 값은 [잰 값: 정답과 견준 연결](#잰-값-정답과-견준-연결)에 있다.

<details>
<summary><strong>TypeScript, JavaScript</strong></summary>

- **정의**: 함수, 메서드, 클래스, 인터페이스, 타입, enum, 파일 맨 바깥의 변수.
    - `export default` 뒤에 이름 없이 적은 함수, 클래스, 호출, 객체는 `default` 라는 정의다.
- **호출**: `f()`, `a.f()`, 대문자로 시작하는 JSX 요소(`<Button />`).
- **import**: `oxc_resolver` 가 푼다.
    - 파일이 속한 tsconfig 의 경로 별칭, 상속, 프로젝트 참조를 따른다.
    - 패키지의 내보내기 선언을 따른다.
- **확정하는 호출**
    - 같은 파일의 범위나 import 로 정의까지 이어진 `f()`.
    - `this.f()`, static 멤버 `C.f()`, 통째로 가져온 `ns.f()`.
    - 대상의 타입이 소스에 이름 하나로 적힌 호출: `x: T`, `new T()`, `x as T`.
    - 돌려주는 타입을 아는 함수의 값을 거친 호출: `f().g()`.
- **미확정으로 답하는 호출**: 대상의 타입을 소스에서 이름 하나로 읽지 못한 호출.
    - 콜백의 타입 추론, 이름 둘 이상을 합친 타입, 교차 타입, 튜플은 따라가지 않는다.
- **컴파일러와 다를 수 있는 곳**: 타입을 좁히는 검사를 따라가지 않는다.
    - `instanceof` 나 `x is T` 뒤의 호출도 적힌 타입의 멤버로 잇는다.
- **읽지 않는 것**
    - `require()` 와 타입 자리의 `import()`.
    - 선언 파일(`.d.ts` `.d.mts` `.d.cts`).
    - `node_modules` 와 `.gitignore` 에 든 파일.
- **잰 저장소**: nest, immich, outline, vue-core, vscode, shadcn-admin.

</details>

<details>
<summary><strong>Python</strong></summary>

- **정의**: 함수, 클래스, 메서드, 파일 맨 바깥의 변수.
    - 꾸민 함수는 꾸밈까지가 정의다.
- **호출**: 이름만으로 부른 호출과 대상을 거쳐 부른 호출.
    - 괄호 없는 꾸밈(`@f`)은 호출로 세지 않는다.
- **import**: 엔진이 직접 푼다. 상대 import 와 저장소 안의 패키지 뿌리다.
    - `pyproject.toml`, `setup.py`, `setup.cfg` 가 있는 폴더가 프로젝트다.
    - 뿌리는 그 폴더, 그 아래 `src`, 설정이 선언한 소스 폴더다.
- **확정하는 호출**
    - 이름만으로 부른 호출.
    - `self` 와 `cls`, `super()` 를 거친 호출.
    - 적힌 타입을 거친 호출: `T`, `Optional[T]`, `T | None`.
    - 클래스를 불러 담은 이름(`x = T()`), `with f() as x`, `@property`.
    - 조상이 여럿이면 Python 의 차례(C3 선형화)에서 가장 앞선 것만 잇는다.
- **읽지 않는 것**: 설치된 바깥 패키지, `__all__`.
    - 스텁 파일(`.pyi`)은 색인하지 않는다.
- **잰 저장소**: flask, pytest, fastapi, sqlalchemy, django, langchain, home-assistant.

</details>

<details>
<summary><strong>Go</strong></summary>

- **정의**: 함수, 메서드, 인터페이스, 이름 붙인 타입, 패키지 맨 바깥의 변수.
    - 메서드의 주인은 리시버에 적은 타입이다.
- **호출**: 호출하는 곳을 모두 읽는다. `go` 와 `defer` 뒤의 호출도 센다.
- **import**: `go.mod` 와 `go.work` 를 읽어 저장소 안의 패키지 폴더로 푼다.
- **빌드 하나**: linux/amd64 에 cgo 를 끈 빌드가 엮지 않는 파일은 다른 파일과 잇지 않는다.
    - Go 정의를 찾은 답에는 그 빌드를 `analysis:` 줄에 적는다.
- **확정하는 호출**
    - 이름만으로 부른 호출. 같은 패키지와 점 import 로 들여온 패키지에서 찾는다.
    - 패키지 이름을 거쳐 부른 호출 `p.X()`.
    - 값의 타입을 소스에서 읽을 수 있는 메서드 호출.
    - 그 타입은 리시버, 매개변수, 지역 변수, 구조체 필드, 패키지 맨 바깥의 변수에서 읽는다.
    - 호출한 자리에 적힌 타입, 그릇에서 꺼낸 원소, 함수 값을 부른 결과에서도 읽는다.
    - 별칭은 가리키는 타입과 같은 타입이다.
    - 타입에 없는 메서드는 끼워 넣은 타입에서 찾고, 가장 얕은 곳에 꼭 하나 있는 것으로 잇는다.
- **`go/types` 와 대조한 값**: 공개 저장소 6개에서 견줬다.
    - 이름만으로 부른 호출의 정답 연결 37,822개와 패키지 이름을 거친 호출의 20,870개를 모두 이었고 잘못 이은 것은 없다.
    - 메서드 호출의 정답 연결 66,937개 가운데 65,339개(97.61%)를 이었고 잘못 이은 것은 없다.
- **정답과 다른 점**
    - 심볼릭 링크는 따라가지 않는다.
- **잰 저장소**: cobra, gin, caddy, hugo, etcd, prometheus.

</details>

<details>
<summary><strong>Java</strong></summary>

- **정의**: 클래스, 인터페이스, enum, record, 어노테이션 타입, 메서드, 생성자.
- **호출**: 이름만으로 부른 호출(`f()`, `this(...)`, `super(...)`, `new T()`)과 대상을 거쳐 부른 호출.
- **import**: 저장소 안에서 그 타입을 적은 파일이나 패키지 이름으로 푼다.
    - 소스 뿌리는 파일마다 `package` 문으로 찾는다. 빌드 파일은 읽지 않는다.
- **확정하는 호출**
    - 이름만으로 부른 호출. 감싼 클래스, 그 조상, static import 에서 찾는다.
    - `new T()`, `this(...)`, `super(...)`. 생성자로 잇는다.
    - 대상의 타입을 소스에서 읽을 수 있는 호출. 타입 이름(`T.f()`)과 다른 호출이 돌려준 값을 거친 호출도 든다.
    - 오버로드는 인자 수로 고르고, 인자 타입을 알면 인자 타입으로도 고른다.
    - 물려받은 메서드는 클래스 줄기를 따라 찾는다.
    - 줄기에 저장소에 없는 클래스(JDK 나 라이브러리의 클래스)가 있으면 잇지 않는다.
    - 그 이름의 메서드를 꼭 하나 적은 클래스는 예외다. 그 메서드로 잇는다.
- **미확정으로 답하는 호출**: 메서드 하나로 정하지 못한 호출.
- **`javac` 와 대조한 값**: 공개 저장소 6개에서 견줬다.
    - 호출하는 곳 590,508곳 가운데 엔진이 빠뜨린 곳은 3곳이다. 모두 NUL 바이트가 든 파일 하나에 있다.
    - 정답이 가리킨 정의 40,132개는 이름과 줄 범위가 모두 같다.
    - 저장소 안으로 푼 import 연결 42,705개가 모두 같다.
    - gson, junit, rxjava, netty 에서 이름만으로 부른 호출의 정답 연결 105,424개 가운데 95,372개(90.47%)를 이었다.
    - 같은 넷에서 대상을 거친 호출의 정답 연결 217,280개 가운데 176,077개(81.04%)를 이었다.
    - 정답과 다른 저장소 안의 정의로 이은 확정 연결은 없다.
    - 대상을 거친 호출 가운데 미확정으로 답한 정답 연결 41,203개는 모두 후보에 정답의 정의가 있다.
- **정답과 다른 점**
    - 확정 연결 750개가 정답이 풀지 못한 자리에 있다.
    - netty 의 확정 연결 57개는 정답이 저장소 밖으로 푼 자리에 있다.
- **잰 저장소**: spring-petclinic, gson, commons-lang, junit, rxjava, netty.

</details>

<details>
<summary><strong>Rust (정답 도구만)</strong></summary>

- 엔진은 아직 Rust 파일을 읽지 않는다.
- 정답 도구는 `measure/truth-rust.sh` 다.
    - rust-analyzer 를 라이브러리로 부른다.
    - 빌드 스크립트와 절차 매크로는 돌리지 않는다.
- 공개 저장소 6개의 정답을 만들었다: fd, ripgrep, serde, helix, rust-analyzer, tokio.

</details>

---

## 동작 방식

```text
   source files                                     coding agent
   .ts .js .py .go .java                        (Claude Code, Codex)
          |                                              |
          v                                              |  MCP over stdio
+--------------------+    +--------------------+         v
| tree-sitter        |    | import resolution  |    +-----------------+
| + rules/*.scm      |--->| TS/JS oxc_resolver |    | galpi serve     |
| defs, calls, scope |    | others  built in   |    | find_symbol     |
+--------------------+    +---------+----------+    +--------+--------+
                                    | write                  | read
                                    v                        v
   file watcher (notify)    +----------------------------------------+
   changed files only ----->| <worktree>/.galpi/index.sqlite   (WAL) |
                            +----------------------------------------+
```

1. **읽기**: 파일마다 정의, 호출하는 곳, 이름의 범위, import 를 읽는다.
    - tree-sitter 와 `rules/<언어>.scm` 을 쓴다(`src/extract.rs`).
2. **잇기**: import 문자열을 파일로 풀고, 호출을 정의에 잇는다.
    - TypeScript 와 JavaScript 는 `oxc_resolver` 가 푼다.
    - Python, Go, Java 는 엔진이 직접 푼다.
    - 호출마다 확정인지 미확정인지 가린다(`src/index.rs`, `src/query.rs`).
3. **저장**: `<worktree>/.galpi/index.sqlite` 에 적는다.
    - 읽는 쪽이 쓰는 쪽을 기다리지 않게 WAL 로 연다.
4. **답하기와 갱신**: `galpi serve` 가 표준 입출력의 MCP 로 `find_symbol` 에 답한다.
    - 뒤에서는 파일 변경 알림을 모아 고친 파일만 다시 읽는다(`src/serve.rs`).

<sub>갱신한 그래프가 처음부터 색인한 그래프와 같은지는 `tests/sync.rs` 가 본다.<br>
아무렇게나 한 수정을 되풀이하는 시험이다.</sub>

---

## 명령과 설정

### 명령

| 명령 | 하는 일 |
| --- | --- |
| `galpi serve` | MCP 서버를 띄운다. 파일 변경을 지켜보며 색인을 맞춘다. |
| `galpi index` | 색인을 만들거나 디스크와 맞춘다. |
| `galpi find` | 서버와 같은 질의를 명령줄에서 한다. |
| `galpi install` | 찾은 에이전트에 서버를 등록하고 첫 질의까지 해 본다. |
| `galpi uninstall` | 그 등록을 뺀다. |
| `galpi edges` | 파일마다 import 연결을 한 줄에 JSON 하나로 찍는다. 측정에 쓴다. |
| `galpi calls` | 파일마다 정의와 호출을 한 줄에 JSON 하나로 찍는다. 측정에 쓴다. |
| `galpi --version` | 버전을 찍는다. |

```sh
galpi find <이름>                   # 이름으로 묻는다
galpi find <이름> --file <경로>     # 같은 이름이 여러 파일에 있을 때 한 파일의 정의를 다 받는다
galpi find --file <경로>            # 그 파일의 정의 목록을 본다
galpi find <이름> --limit 20        # 한 번에 받을 줄 수를 바꾼다
galpi find <이름> --cursor <표식>   # 앞 답의 다음 페이지를 받는다
galpi find <이름> --no-source       # 정의의 소스를 뺀다
galpi find <이름> --no-snippets     # 호출한 줄을 뺀다
```

| 옵션 | 뜻 | 기본값 |
| --- | --- | --- |
| `--root <폴더>` | 묶일 폴더 | 지금 폴더가 든 git worktree |
| `--db <파일>` | 색인 파일 | `<root>/.galpi/index.sqlite` |
| `--limit <n>` | 답의 줄 수 | 60 |
| `--agent <이름>[,<이름>]` | 등록하거나 뺄 에이전트 | 네 에이전트 모두 |

- `--root` 와 `--db` 는 `install` 과 `uninstall` 을 뺀 모든 명령이 받는다.
    - 에이전트는 서버를 폴더 인자 없이 띄운다. 설치의 자체 점검도 같은 조건으로 한다.
- `--limit` 은 `find` 와 `serve` 가 받는다.
    - `serve --limit` 은 모든 답을 그 줄 수로 고정한다. 요청의 `limit` 은 읽지 않는다.
- `--agent` 는 `install` 과 `uninstall` 이 받는다.
    - 이름은 [에이전트 등록](#에이전트-등록)의 표에 있다.

### MCP 도구 `find_symbol`

| 인자 | 형 | 뜻 |
| --- | --- | --- |
| `name` | string | 함수, 메서드, 클래스, 인터페이스, 타입, enum 의 이름.<br>`Class.method` 처럼 주인을 붙일 수 있다. |
| `file` | string | worktree 맨 위에서 본 경로.<br>같은 이름이 여러 파일에 있을 때 한 파일의 정의를 다 받는다.<br>`name` 없이 주면 그 파일의 정의 목록을 준다. |
| `limit` | integer | 한 번에 받을 줄 수. 답의 모든 줄을 센다. 기본 60.<br>20보다 작으면 항목 수에 걸고, 답 전체는 20줄 안에 둔다. |
| `cursor` | string | 앞 답이 준 이어받기 표식.<br>같은 `name` 과 `file` 로 보낸다. |
| `source` | boolean | `false` 면 정의의 소스를 뺀다. 기본 `true`. |
| `snippets` | boolean | `false` 면 호출한 줄을 뺀다. 기본 `true`. |

<sub>`name` 과 `file` 가운데 하나는 있어야 한다.</sub>

### 답의 형식

```text
$ galpi find errToString --limit 20
worktree <worktree 폴더> @ none.bf15e179199844ae.1
shared/utils/error.ts:17-19 function errToString
17| export function errToString(value: unknown): string {
18|   return value instanceof Error ? value.message : String(value);
19| }
callers: 129 confirmed, 0 unconfirmed
app/actions/definitions/shares.tsx
  175 saveShareExpiry | toast.error(errToString(err));
app/components/Collection/CollectionEdit.tsx
  27 CollectionEdit.CollectionEdit_ | toast.error(errToString(error));
app/components/Collection/CollectionNew.tsx
  30 CollectionNew.CollectionNew_ | toast.error(errToString(error));
app/components/CollectionDuplicateDialog.tsx
  41 CollectionDuplicateDialog | toast.error(errToString(err));
app/components/CommentDeleteDialog.tsx
  25 CommentDeleteDialog.handleSubmit | toast.error(errToString(err));
app/components/ConfirmMoveDialog.tsx
  54 ConfirmMoveDialog.handleSubmit | toast.error(errToString(err));
more: 123 omitted; cursor 9:3:43f12eb73214708f.none.bf15e179199844ae.1
```

<sub>공개 저장소 outline 의 복사본에서 돌린 출력이다(2026-12-18). 첫 줄의 폴더만 줄여 적었다.<br>
이 복사본에는 커밋이 없어 커밋 자리가 `none` 이다.</sub>

```text
$ galpi index
<worktree 폴더>: 2560 files, 14078 symbols, 114474 calls, 26104 imports in <n> ms (added 2560, removed 0, modified 0)

$ galpi find errToStrin
worktree <worktree 폴더> @ none.bf15e179199844ae.1
no definition named "errToStrin"
similar names:
errToString function shared/utils/error.ts:17

$ galpi find --file shared/utils/error.ts
worktree <worktree 폴더> @ none.bf15e179199844ae.1
shared/utils/error.ts: 3 definitions
7-9 function toError
17-19 function errToString
29-34 function errToId
```

<sub>`<n> ms` 는 걸린 시간 자리다.<br>
부하가 큰 장비에서 받은 출력이라 잰 값으로 쓰지 않는다.</sub>

Go 의 답에는 호출 연결을 계산한 빌드를 적는다.

```text
$ galpi find WriteStringAndCheck --limit 20
worktree <worktree 폴더> @ none.1210cb7df6acfea0.1
analysis: Go linux/amd64 (CGO_ENABLED=0)
cobra.go:243-246 function WriteStringAndCheck
243| func WriteStringAndCheck(b io.StringWriter, s string) {
244| 	_, err := b.WriteString(s)
245| 	CheckErr(err)
246| }
callers: 61 confirmed, 0 unconfirmed
bash_completions.go
  37 writePreamble | WriteStringAndCheck(buf, fmt.Sprintf("# bash completion for %-36s -*- shell-script -*-\n", name))
  38 writePreamble | WriteStringAndCheck(buf, fmt.Sprintf(`
  406 writePostscript | WriteStringAndCheck(buf, fmt.Sprintf("__start_%s()\n", name))
  407 writePostscript | WriteStringAndCheck(buf, fmt.Sprintf(`{
  437 writePostscript | WriteStringAndCheck(buf, fmt.Sprintf(`if [[ $(type -t compopt) = "builtin" ]]; then
more: 56 omitted; cursor 9:3:fdcb9c7274e70204.none.1210cb7df6acfea0.1
```

<sub>공개 저장소 cobra 의 복사본에서 돌린 출력이다(2026-12-18).</sub>

<details>
<summary><strong>답의 줄마다의 뜻</strong></summary>

| 줄 | 뜻 |
| --- | --- |
| `worktree <폴더> @ <커밋>.<지문>` | 첫 줄. 어느 worktree 의 어느 시점인지다.<br>커밋은 앞 12자만 적는다. |
| `refreshing: all`<br>`refreshing: <n> files: …` | 반영하지 못한 변경이 있을 때만 나온다.<br>파일 이름은 셋까지 적는다. |
| `error <종류>: <설명>` | 거절일 때만 나오고 거기서 끝난다. |
| `analysis: <빌드>` | Go 에만 나온다. 호출 연결을 계산한 빌드다. |
| `"<이름>" is defined in <n> files` | 이름이 2~4개 파일에 있다. 파일마다 갈래가 이어진다. |
| `<파일>:<시작>-<끝> <종류> <이름>` | 찾은 정의. 주인이 있으면 `주인.이름` 이다. |
| `  call <파일>:<줄> <부른함수> \| <호출한줄>` | 호출하는 곳 하나를 파일과 한 줄에 적은 것.<br>그 자리에 남은 줄이 하나일 때 쓴다. |
| `<줄번호>\| <소스>` | 정의의 소스. |
| `callers: <n> confirmed, <m> unconfirmed` | 호출하는 곳의 전체 수. |
| `<파일>`<br>`  <줄> <부른함수> \| <호출한줄>` | 호출하는 곳.<br>파일 이름은 그 파일의 호출 위에 한 번만 적는다. |
| `<파일> (changed since indexed)` | 색인한 뒤에 바뀐 파일이다.<br>그 아래에는 호출한 줄을 보여 주지 않는다. |
| `unconfirmed: …`<br>`  candidate <파일>:<줄> …` | 여기부터 미확정이다.<br>가리킬 수 있는 정의를 먼저 적는다. |
| `more: <n> omitted; cursor <표식>` | 마지막 줄. 미룬 수와 이어받기 표식이다.<br>갈래에서는 함께 보낼 `file` 도 적는다. |

<sub>거절의 종류는 `not_ready`, `revision_changed`, `bad_cursor`, `no_project` 다.</sub>

미확정이 있는 답은 이렇게 이어진다.

```text
callers: 109 confirmed, 222 unconfirmed
...
unconfirmed: the receiver's type is unknown; 8 definitions are named post
  candidate app/models/User.test.ts:7 variable
  candidate app/models/base/Model.test.ts:8 variable
  candidate app/utils/ApiClient.ts:427 method in ApiClient
  ...
```

<sub>같은 outline 복사본에서 `galpi find ApiClient.post` 가 낸 답의 일부다. `...` 은 줄인 자리다.</sub>

</details>

### 에이전트 등록

| 에이전트 | `--agent` | 설정 파일 | 등록하는 자리 |
| --- | --- | --- | --- |
| Claude Code | `claude` | `~/.claude.json` | `mcpServers.galpi` |
| Codex | `codex` | `~/.codex/config.toml` | `[mcp_servers.galpi]` |
| Cursor | `cursor` | `~/.cursor/mcp.json` | `mcpServers.galpi` |
| Gemini CLI | `gemini` | `~/.gemini/settings.json` | `mcpServers.galpi` |

| 에이전트 | 설정 자리를 옮기는 환경 변수 | 확인한 범위 |
| --- | --- | --- |
| Claude Code | `CLAUDE_CONFIG_DIR` | `claude mcp get galpi` 가 서버에 연결됐다 |
| Codex | `CODEX_HOME` | `codex mcp get galpi` 가 등록을 읽었다 |
| Cursor | 없음 | 설정 파일 시험만. 에이전트로는 확인하지 않았다 |
| Gemini CLI | `GEMINI_CLI_HOME` | 설정 파일 시험만. 에이전트로는 확인하지 않았다 |

<sub>확인에 쓴 판은 Claude Code 2.1.341 과 codex-cli 0.174.0 이다(2026-12-13).<br>
에이전트가 대화 중에 이 도구를 부르는 것은 이 명령들로 돌려 보지 않았다.</sub>

### 파일

| 자리 | 내용 |
| --- | --- |
| `<worktree>/.galpi/index.sqlite` | 색인. worktree 마다 하나다.<br>폴더 안의 `.gitignore` 가 git 이 보지 않게 한다. |
| `~/.local/bin/galpi` | 한 줄 설치가 두는 실행 파일.<br>`GALPI_BIN_DIR` 로 바꾼다. |
| `*.galpi-backup` | 설치기가 설정 파일 옆에 남기는 원본.<br>처음 고칠 때 한 번만 만들고 덮어쓰지 않는다. |

---

## 문제 해결

- **`no project: run inside a git worktree or pass --root <dir>`**
    - 원인: git worktree 밖에서 돌렸다.
    - 해결: 저장소 폴더로 가서 돌린다. 또는 `--root <폴더>` 로 폴더를 준다.
- **`error no_project: Started outside a project. …`**
    - 원인: 에이전트가 서버를 저장소 밖의 폴더에서 띄웠다.
    - 해결: 에이전트를 저장소 폴더에서 시작한다.
- **`error not_ready: This worktree's graph is still being built. Ask again shortly.`**
    - 원인: 처음 색인하는 중이거나, 옆 worktree 에서 옮겨 온 색인을 맞추는 중이다.
    - 해결: 잠시 뒤 다시 묻는다. 미리 만들어 두려면 `galpi index` 를 돌린다.
- **`error revision_changed: The graph changed since the first page. …`**
    - 원인: `cursor` 를 받은 뒤 그래프가 바뀌었다.
    - 해결: 첫 페이지를 버리고 `cursor` 없이 다시 묻는다.
- **`error bad_cursor: This cursor belongs to a different query. …`**
    - 원인: 표식을 준 페이지와 다른 `name` 이나 `file` 로 보냈다.
    - 해결: 같은 `name` 과 `file` 로 보낸다. `file <경로>` 뒤에 적힌 표식은 그 `file` 과 함께 보낸다.
- **``"<이름>" is defined in <n> files; pass `file` to choose one``**
    - 원인: 같은 이름이 4개보다 많은 파일에 있다.
    - 해결: 목록에서 골라 `--file <경로>` 를 붙여 다시 묻는다.
- **답에 `refreshing: all` 이 계속 붙는다**
    - 원인: 서버가 파일 감시를 걸지 못했다.
    - 확인: 서버의 표준 오류에 `galpi: cannot watch` 로 시작하는 줄이 있는지 본다.
- **`galpi: checksum mismatch for <파일>: … Nothing was installed.`**
    - 원인: 받은 파일의 SHA-256 이 다르다. 깔린 것은 없다.
    - 해결: 설치 명령을 다시 돌린다.
- **`galpi: unsupported system: <이름> (macOS and Linux only)`**
    - 원인: Windows 는 지원하지 않는다.
- **`<에이전트>: failed: <까닭>`**
    - 원인: 그 에이전트의 설정을 고치지 못했다. 다른 에이전트의 등록은 그대로 된다.
        - 주석이 든 JSON 과 줄바꿈이 CRLF 인 TOML 은 건드리지 않는다.
    - 해결: [에이전트 설정을 손으로 적기](#직접-빌드해-쓰기)대로 직접 적는다.
- **`galpi: <폴더> is not on your PATH. …`**
    - 원인: 실패가 아니다. 에이전트는 실행 파일을 절대 경로로 부른다.
    - 해결: `galpi` 를 직접 칠 때만 셸 설정에 한 줄을 더한다.
        - `export PATH="$HOME/.local/bin:$PATH"`

---

## 개발

```sh
cargo test --release                                          # 관문 시험
SYNC_SEED=7 SYNC_STEPS=400 cargo test --release --test sync   # 갱신 규칙을 고친 뒤
sh measure/calls.sh                                           # 읽는 규칙을 고친 뒤
sh measure/install.sh                                         # 설치기를 고친 뒤
```

- 갱신 규칙(`src/index.rs`)을 고쳤으면 `SYNC_SEED` 를 바꿔 가며 여러 번 돌린다.
- 읽는 규칙(`rules/`, `src/extract.rs`)을 고쳤으면 호출 연결을 다시 잰다.
    - `measure/calls.sh` 는 Python 에 `PYTHON=1`, Go 에 `GO=1`, Java 에 `JAVA=1` 을 준다.
- 측정은 `measure/corpus/` 에 적힌 공개 저장소를 `.corpus/` 에 내려받아 쓴다.
- `measure/install.sh` 는 진짜 에이전트 설정을 읽지도 쓰지도 않는다.
- 언어마다 다른 규칙은 Rust 코드가 아니라 `rules/` 의 규칙 파일에 쓴다.
- 다른 도구의 코드는 옮기지 않는다.

## 기여

이슈와 PR 을 반긴다. 변경이 머지되려면 필요한 것은 [CONTRIBUTING.md](CONTRIBUTING.md)(영어)에 있다.

- `cargo test --release` 가 통과해야 한다.
- 언어 규칙은 Rust 코드가 아니라 `rules/` 에 있다. 고쳤으면 `measure/calls.sh` 로 호출 연결을 다시 잰다.
- 보안 문제는 [SECURITY.md](SECURITY.md) 대로 비공개로 알린다.

## 라이선스

[MIT](LICENSE-MIT) 와 [Apache-2.0](LICENSE-APACHE) 가운데 하나를 골라 쓴다.

---

<div align="center">

<sub>[버그 알리기](https://github.com/beenchangseo/galpi/issues) | [기능 제안](https://github.com/beenchangseo/galpi/issues)</sub>

</div>
