<div align="center">

<img src="assets/logo.svg" width="92" height="92" alt="Galpi">

# galpi

함수의 호출 위치, 변경 영향 범위, 그 함수에 닿는 테스트를 찾습니다.<br>
코딩 에이전트가 물으면 Galpi의 로컬 MCP 서버가 현재 Git 워크트리의 색인으로 답합니다.

<a href="#조회-예시"><img src="docs/galpi-teaser.gif" width="780" alt="Greeter.greet의 정의, 확정 호출 한 건, 미확정 호출의 후보 두 개를 보여 주는 Galpi 데모"></a>

[빠른 시작](#빠른-시작) &nbsp; [벤치마크](measure/README.md) &nbsp; [English](README.md)

</div>

## 빠른 시작

Codex가 설치돼 있다면 색인할 Git 워크트리에서 아래 두 줄을 실행합니다. Galpi는 macOS와 Linux의 arm64, x86_64를 지원합니다.

```sh
curl -fsSL https://raw.githubusercontent.com/beenchangseo/galpi/main/install.sh | sh
codex "Galpi를 사용해서 함수 하나의 정의와 확정 호출 위치를 보여 주세요."
```

Claude Code를 쓰는 경우 둘째 줄의 `codex`를 `claude`로 바꿉니다. 설치 프로그램은 감지한 에이전트에 Galpi를 등록하고 연결을 확인합니다. 실행 중인 에이전트는 이 워크트리에서 다시 시작합니다.

## 물어볼 수 있는 것

에이전트는 도구 하나(`find_symbol`)로 묻습니다. 터미널에서도 똑같이 물을 수 있습니다.

| 알고 싶은 것 | 터미널 명령 |
| --- | --- |
| 누가 이 심볼을 호출하는지 | `galpi find Greeter.greet` |
| 고치면 어디까지 닿는지(호출자의 호출자 포함) | `galpi find Greeter.greet --show impact` |
| 어느 테스트 파일이 여기에 닿는지 | `galpi find Greeter.greet --show tests` |
| 무엇을 호출하고, 그 정의가 어디 있는지 | `galpi find greetUser --show calls` |
| 한 심볼에서 다른 심볼로 어떻게 이어지는지 | `galpi find "greetUser -> Greeter.greet"` |
| `main` 이후 바꾼 코드가 어디에 닿는지 | `galpi find --diff main` |

모든 질문과 찾지 못하는 것은 [참고 문서(영문)](docs/reference.md#questions)에 있습니다.

## 코드 그래프 도구 비교

| 도구 | 색인 위치 | 대표 용도 |
| --- | --- | --- |
| Galpi | Git 워크트리별 SQLite | 심볼의 호출 위치, 변경 영향 범위, 그 심볼에 닿는 테스트, 두 심볼 사이의 호출 경로를 찾습니다. 미확정 호출은 후보와 함께 보여 줍니다. |
| [CodeGraph](https://github.com/colbymchenry/codegraph#how-it-works) | 로컬 프로젝트의 SQLite | 로컬 프로젝트의 소스, 호출 경로, 변경 영향, 영향받는 테스트를 살펴봅니다. |
| [SpannerCG](https://github.com/cloudspannerecosystem/spannercg#get-started) | 공유 Cloud Spanner 또는 로컬 Spanner Omni | 색인한 여러 저장소의 호출 경로, 변경 영향, 영향받는 테스트를 조회합니다. |

## 에이전트 설정

설치 프로그램은 [에이전트 33종(영문)](docs/installation.md#agent-configuration)을 감지할 수 있으며, 설치된 에이전트에 Galpi를 등록합니다.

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
  4 greetUser | return greeter.greet();
unconfirmed: the receiver's type is unknown; 2 definitions are named greet
  candidate src/greeter.ts:2 method in Greeter
  candidate src/greeter.ts:8 method in Logger
src/main.ts
  8 greetUnknown | return greeter.greet();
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
