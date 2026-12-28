<div align="center">

<img src="assets/logo.svg" width="72" height="72" alt="Galpi">

# galpi

**함수의 호출 위치, 변경 영향 범위, 닿는 테스트를 바로 찾습니다.**

Git 워크트리별 SQLite 색인으로 코딩 에이전트에 답하는 로컬 MCP 서버입니다.<br>
타입을 알 수 없는 호출은 추측하지 않고 후보만 보여 줍니다.

`TypeScript` · `JavaScript` · `Python` · `Go` · `Java` · `Rust`

<sub>**단일 Rust 바이너리** · MCP 도구 2개(`find_symbol`, `change_signature`) · 에이전트 33종 자동 감지 · 클라우드·API 키 없음</sub>

28개 저장소 중앙값 **누락 0.03% · 오탐 0.04%** &nbsp;·&nbsp; `rg + Read` 대비 **응답 토큰 6.1배 절감** &nbsp;·&nbsp; 호출자 답 **15–130 ms**(글자 검색 포함)<br>
<sub>컴파일러 5종 대조 ([정확도](measure/README.md#call-links-across-tools)) · 1,153 vs 6,979 토큰, 출력 제한 `rg + Read` 기준 ([토큰](measure/README.md#stratified-100-symbol-response-efficiency)) · 피크 메모리 115–290 MB ([속도](measure/README.md#speed-and-size))</sub>

[빠른 시작](#빠른-시작) &nbsp;·&nbsp; [물어볼 수 있는 것](#물어볼-수-있는-것) &nbsp;·&nbsp; [벤치마크](measure/README.md) &nbsp;·&nbsp; [English](README.md)

<a href="#조회-예시"><img src="docs/galpi-teaser.gif" width="780" alt="Greeter.greet의 정의, 확정 호출 한 건, 미확정 호출의 후보 두 개를 보여 주는 Galpi 데모"></a>

</div>

## 빠른 시작

색인할 Git 워크트리에서 설치합니다(macOS·Linux, arm64·x86_64). 설치 프로그램이 [에이전트 33종(영문)](docs/installation.md#agent-configuration) 가운데 설치된 도구를 찾아 자동 등록하고 연결까지 확인합니다.

```sh
curl -fsSL https://raw.githubusercontent.com/beenchangseo/galpi/main/install.sh | sh
```

<sub>Homebrew로 설치할 경우: `brew install beenchangseo/tap/galpi && galpi install`</sub>

설치 후 같은 워크트리에서 바로 확인해 보세요. 실행 중인 에이전트는 재시작이 필요합니다.

**Claude Code**

```sh
claude "Galpi를 사용해 함수 하나의 정의, 확정 호출 위치, 닿는 테스트를 보여 주세요."
```

**Codex**

```sh
codex "Galpi를 사용해 함수 하나의 정의, 확정 호출 위치, 닿는 테스트를 보여 주세요."
```

지침에 적혀 있지 않으면 에이전트는 Galpi를 거의 부르지 않습니다. Claude Code와 Codex에는 설치 프로그램이 [지침을 넣을지 묻습니다](docs/installation.md#instructions-for-the-agent). 다른 에이전트에는 `AGENTS.md` 같은 지침 파일에 아래 한 줄을 넣습니다.

```text
Before you search or read code files, use galpi's `find_symbol` tool, or `galpi find <name>` in a shell, to find definitions and their callers. The answer includes a text search for the name, so do not grep for it again. To add or remove a parameter, call `change_signature` first: it edits the definition, every override and every call.
```

## 물어볼 수 있는 것

에이전트는 도구 하나(`find_symbol`)로 묻습니다. 터미널에서도 똑같이 물을 수 있습니다.

| 알고 싶은 것 | 터미널 명령 |
| --- | --- |
| 누가 이 심볼을 호출하는지 | `galpi find Greeter.greet` |
| 고치면 어디까지 닿는지(호출자의 호출자 포함) | `galpi find Greeter.greet --show indirect_callers` |
| 어느 테스트 파일이 여기에 닿는지 | `galpi find Greeter.greet --show tests` |
| 무엇을 호출하고, 그 정의가 어디 있는지 | `galpi find greetUser --show calls` |
| 한 심볼에서 다른 심볼로 어떻게 이어지는지 | `galpi find "greetUser -> Greeter.greet"` |
| 필드나 속성을 어디서 쓰고 어디서 읽는지(TypeScript, JavaScript) | `galpi find Order.status` |
| 어느 파일이 라이브러리나 그 안의 이름을 쓰는지 | `galpi find lodash` |
| `main` 이후 바꾼 코드가 어디에 닿는지 | `galpi find --diff main` |

모든 질문과 찾지 못하는 것은 [참고 문서(영문)](docs/reference.md#questions)에 있습니다.

## 매개변수를 한 번에 바꾸기

`change_signature`(터미널에서는 `galpi change`)는 매개변수 하나를 한 번에 더하거나 뺍니다. 정의, 그것을 재정의하거나 구현한 곳, 그래프가 확정한 호출을 모두 고칩니다. 확신할 수 없는 호출은 고치지 않고 알려 주며, 고친 파일이 문법에 맞지 않게 되면 아무것도 쓰지 않습니다. galpi에서 파일을 쓰는 도구는 이것 하나입니다. 에이전트가 galpi 서버 전체를 묻지 않고 쓰게 해 두었다면 [이제 파일도 묻지 않고 고칩니다(영문)](docs/installation.md#agent-configuration).

```sh
galpi change Greeter.greet --parameter "origin: string" --argument "'web'" --position 0
```

[어떻게 정하고 무엇을 남기는지](docs/reference.md#change-a-signature)(영어).

## 핵심 벤치마크 요약

| 측정 항목 (기본 설정) | **galpi 0.3.0** | CodeGraph 1.6.7 | SpannerCG 0.1.19 | Gortex v0.64.14 |
| --- | ---: | ---: | ---: | ---: |
| 호출 링크 누락 / 오탐 (28개 저장소 중앙값) | **0.03% / 0.04%** | 10.37% / 2.09% | 31.30% / 22.18% | 28.18% / 20.34% |
| `outline` (2,560파일) 첫 색인 / 피크 메모리 | **3.5초 / 115 MB** | 6.8초 / 1,609 MB | 5.1초 / 1,836 MB | 28.6초 / 3,658 MB |
| `outline` 편집 후 재조회 (실행 중 서버) | **80 ms** | 1,147 ms | 343 ms | 196 ms |
| 새 세션 첫 응답 | **8–10 ms** | 425–703 ms | 263–427 ms | — |
| 턴당 고정 MCP 스키마 비용 (도구 수) | **1,197 tok (1개)** | 1,224 tok (1개) | — | 4,863 tok (21개) |

<sub>2026년 12월 23일 Apple M4(24 GB)에서 컴파일러 5종(`tsc`, `pyright`, `go/types`, `javac`, `rust-analyzer`)과 대조 측정. 28개 저장소 전체 표와 미관측 저장소 5종, 재현 스크립트는 [measure/README.md](measure/README.md)에 있습니다. 0.3.3부터는 호출자를 묻는 답에 글자 검색이 붙어, 파일 645~11,688개인 저장소에서 15~130ms가 더 걸립니다.</sub>

**에이전트 세션에서.** 여러 타입이 구현하는 메서드에 매개변수를 더하고, 구현과 호출을 모두 고치는 작업을 Claude Code로 쟀습니다. 과제는 galpi를 시험해 본 적 없는 공개 저장소 20개에서 뽑은 40개, 세션은 1,040개입니다.

| galpi를 견준 상대 | Haiku 5.5: 비용 / 시간 | Opus 5.6: 비용 / 시간 |
| --- | ---: | ---: |
| Claude Code만 | **-54% / -66%** | **-34% / -51%** |
| CodeGraph 1.6.7 | -57% / -64% | -51% / -53% |
| Gortex 0.64.14 | -84% / -80% | -74% / -79% |
| Graphify 0.9.133 | -60% / -86% | -40% / -85% |
| Serena 2.1.0 | -54% / -66% | -38% / -53% |

galpi를 붙인 세션은 97.5%가 모두 맞게 고쳤습니다. Claude Code만 쓰면 Haiku는 85.0%, Opus는 97.5%였습니다. 이 작업은 `change_signature`가 바로 하는 일이고, 세 번째 시도에서 얻은 값입니다. `find_symbol`만 있을 때는 미리 정한 기준 20%에 두 번 못 미쳤습니다. 평소의 세션에서는 아낀 것이 보이지 않았습니다. [자세한 값과 한계(영문)](measure/README.md#adding-a-parameter-to-a-method-that-several-types-implement).

## 코드 그래프 도구 비교

| 도구 | 색인 위치 | 대표 용도 |
| --- | --- | --- |
| **Galpi** | Git 워크트리별 SQLite | 심볼의 호출 위치, 변경 영향 범위, 닿는 테스트, 두 심볼 사이 호출 경로를 찾습니다. 미확정 호출은 추측하지 않고 후보와 함께 보여 줍니다. |
| [CodeGraph](https://github.com/colbymchenry/codegraph#how-it-works) | 로컬 프로젝트의 SQLite | 로컬 프로젝트의 소스, 호출 경로, 변경 영향, 영향받는 테스트를 살펴봅니다. |
| [Gortex](https://github.com/zzet/gortex) | 로컬 데몬의 SQLite 저장소 (다중 저장소) | 다중 저장소 코드 그래프, 시맨틱 검색, 확장 MCP 도구 모음을 함께 씁니다(LSP 연동 선택). |
| [SpannerCG](https://github.com/cloudspannerecosystem/spannercg#get-started) | 공유 Cloud Spanner 또는 로컬 Spanner Omni | 색인한 여러 저장소의 호출 경로, 변경 영향, 영향받는 테스트를 조회합니다. |
| [Graphify](https://github.com/Graphify-Labs/graphify) | 프로젝트 안의 파일, 상주 프로세스 없음 | 코드와 문서, PDF, 그림을 그래프 하나로 봅니다. |
| [Serena](https://github.com/oraios/serena) | 프로젝트마다 언어 서버 | 언어마다 그 언어 서버로 심볼을 찾고 고칩니다. |

### 다른 도구가 더 맞는 경우

Galpi는 한 번에 저장소 하나만, 위에 적은 언어만 읽고, 고치는 것은 매개변수뿐입니다. 아래가 필요하면 그 도구를 그대로 쓰거나 함께 쓰세요.

- **이름 바꾸기, 매개변수 말고 다른 것 고치기**: Serena 또는 Gortex
- **저장소 사이의 계약**(HTTP API와 그것을 부르는 쪽 등): Gortex
- **문서, PDF, 그림**까지 코드와 같은 그래프에서 보기: Graphify
- **웹 경로**와 그것을 처리하는 함수의 연결: CodeGraph
- **다른 언어**: CodeGraph, Gortex, Graphify, Serena는 저마다 30개가 넘는 언어를 다룹니다.

Serena와 Graphify는 Galpi와 다른 질문에 답하므로 나란히 써도 됩니다. CodeGraph와 Gortex는 대부분 같은 질문에 답해서, 둘을 함께 두면 에이전트가 골라야 합니다.

## 플러그인 및 에이전트 확인

`install.sh`는 [에이전트 33종(영문)](docs/installation.md#agent-configuration)을 감지해 설치된 도구에 Galpi를 자동 등록합니다. Claude Code 마켓플레이스 플러그인을 쓰거나 등록 상태를 직접 확인할 때만 아래를 참고하세요.

### Claude Code 플러그인

플러그인은 `PATH`에서 `galpi`를 찾습니다. `command -v galpi`에 경로가 표시되지 않거나 설치 프로그램이 Claude Code에 Galpi를 이미 등록했다면 [플러그인 준비 절차(영문)](docs/installation.md#claude-code-marketplace-plugin)를 먼저 따릅니다.

```sh
claude plugin marketplace add beenchangseo/galpi
claude plugin install galpi@galpi
```

같은 터미널에서 `claude`를 실행하고 `/mcp`에서 Galpi 연결을 확인합니다.

### Codex

설치 프로그램은 Codex를 감지하면 Galpi를 stdio MCP 서버로 등록합니다. 다음 명령으로 등록을 확인합니다.

```sh
codex mcp get galpi
```

`galpi` 항목이 없다면 [Codex에만 등록하는 방법(영문)](docs/installation.md#register-with-codex-only)을 따릅니다. 이 워크트리에서 Codex를 시작하고 `/mcp`에 `galpi`가 표시되는지 확인합니다.

## 조회 예시

`greetUser`의 호출은 `Greeter.greet`로 이어집니다. `greetUnknown`은 리시버 타입을 알 수 없어 정의 후보 두 개를 표시합니다. [파일 두 개로 예시 재현하기](docs/reference.md#try-the-example) (영문) · [실제 터미널 녹화 보기](docs/find-symbol.gif)

<details>
<summary>터미널 출력 전체 보기</summary>

```text
$ ~/.local/bin/galpi find Greeter.greet
src/greeter.ts:2-4 method Greeter.greet
2|   greet() {
3|     return "Hello, Galpi!";
4|   }
callers: 1 confirmed, 1 unconfirmed
src/main.ts
  4 greetUser
    3| export function greetUser(greeter: Greeter) {
    4|   return greeter.greet();
    5| }
unconfirmed: the receiver's type is unknown; 2 definitions are named greet
  candidate src/greeter.ts:2 method in Greeter
  candidate src/greeter.ts:8 method in Logger
src/main.ts
  8 greetUnknown
    7| export function greetUnknown(greeter: any) {
    8|   return greeter.greet();
    9| }
`git grep --untracked -w greet`, already done, finds besides these lines: 1 other definition
```

</details>

## 지원 언어와 색인

TypeScript, JavaScript, Python, Go, Java, Rust를 지원합니다. 각 Git 워크트리의 `.galpi/index.sqlite`에 별도 색인을 저장합니다. MCP 서버를 실행하면 파일 변경을 감지해 색인을 갱신합니다.

## 상세 문서

- [설치, 에이전트 설정, 제거](docs/installation.md) (영문)
- [CLI, MCP, 언어별 지원 범위](docs/reference.md) (영문)
- [정확도와 성능 측정, 재현 방법](measure/README.md) (영문)
- [기여 방법](CONTRIBUTING.md) (영문)

## 라이선스

[MIT](LICENSE-MIT)와 [Apache-2.0](LICENSE-APACHE) 중 원하는 라이선스를 선택해 사용할 수 있습니다.
