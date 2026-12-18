# 시제품 1b - Python import 해석 품질

Rust 로 pyright 와 같은 파일로 Python import 를 푸는지 잰 기록이다. 측정일은 2026-12-11 이다.

## 1. 결론

- 출시 기준(`decisions.md` D8)을 통과했다. 바깥 패키지를 설치하지 않은 상태에서 그렇다.
    - 잘못된 연결: 공개 저장소 7개 모두 0건
    - 빠진 연결: 7개 모두 0건
    - 정답 연결 155,156건이 모두 같은 파일이다.
- 이 결과는 뿌리(import 를 찾기 시작하는 폴더)를 프로젝트별로 잡았을 때의 것이다.
    - 저장소 폴더 하나만 뿌리로 잡으면 여러 패키지가 든 저장소에서 연결의 35%가 빠진다.
- 정답 쪽 연결 가운데 1,098건은 세지 않았다. 이유는 3절에 있다.
- 부품만으로는 못 푼 상대 import 가 9건 있었다. 파일 위치로 직접 풀어 메웠다.

이 결과가 말하는 범위는 5절에 있다.

## 2. 재는 방법

1. Rust 쪽: 저장소 폴더만 받는다.
    - 폴더를 걸어 `.py` 파일과 프로젝트를 찾는다.
    - `ruff_python_parser` 0.0.24 로 파일마다 import 문을 뽑는다. 함수 안, 조건문 안의 것도 포함한다.
    - `ty_module_resolver` 0.0.24 로 import 를 푼다.
2. 정답: pyright 1.1.414 를 프로젝트마다 한 번 돌려 파일별 import 대상 파일 목록을 받는다(`--dependencies --verbose`).
    - Rust 쪽이 찾은 뿌리를 pyright 에 그대로 알려 준다. 프로젝트 폴더가 기준이고 나머지 뿌리는 추가 탐색 경로다.
    - pyright 설정 파일은 출력 폴더에 쓴다. 내려받은 저장소에는 아무것도 쓰지 않는다.
3. 대조: 파일마다 "이 파일이 가져오는 저장소 안 파일의 집합"을 견준다.
    - 같음: 양쪽에 다 있는 연결
    - 빠짐: pyright 에만 있는 연결
    - pyright 는 못 푼 연결: Rust 쪽에만 있는 연결. 잘못된 연결로 센다.

TypeScript 측정과 다른 점이 하나 있다. pyright 는 import 문 하나하나의 결과가 아니라 파일별 대상 목록을 준다. 그래서 "둘 다 풀었는데 다른 파일"은 따로 세지 못한다. 그런 경우가 있으면 Rust 쪽에만 있는 연결로 나타난다.

### 뿌리를 잡는 규칙

두 가지를 쟀다.

- 저장소 폴더만: 저장소 폴더를 프로젝트 하나로 보고 그 뿌리만 쓴다. 안쪽 프로젝트의 뿌리는 쓰지 않는다.
- 프로젝트별: 프로젝트마다 자기 뿌리를 먼저 찾고, 못 찾으면 다른 프로젝트의 뿌리에서 찾는다.
    - 프로젝트는 `pyproject.toml`, `setup.py`, `setup.cfg` 가운데 하나가 있는 폴더다. `__init__.py` 가 있는 폴더는 패키지이므로 프로젝트로 보지 않는다.
    - 프로젝트의 뿌리는 프로젝트 폴더, 그 아래 `src`, `pyproject.toml` 이 선언한 소스 폴더다.
    - 선언을 읽는 자리는 다섯이다: setuptools 의 `packages.find.where` 와 `package-dir`, pytest 의 `pythonpath`, mypy 의 `mypy_path`, pyright 의 `extraPaths`.

두 규칙 모두, 뿌리에서 못 찾은 import 는 부품이 그 파일의 위 폴더 가운데 패키지가 아닌 폴더에서 다시 찾는다. 부품에 들어 있는 동작이다.

### import 문 하나가 만드는 연결

| import 문 | 연결 |
| --- | --- |
| `import a.b.c` | `a`, `a.b`, `a.b.c` 의 파일 |
| `import a.b.c as x` | `a.b.c` 의 파일 |
| `from a.b import c` | `a.b` 의 파일. `c` 가 하위 모듈이면 그 파일도 |
| `from a.b import *` | `a.b` 의 파일 |

실행할 때는 어느 경우든 `a` 와 `a.b` 를 불러온다. 위 표는 pyright 가 세는 방식에 맞춘 것이다.

### 시험 자료

공개 저장소 7개를 커밋을 고정해 받았다. 목록과 커밋은 `prototypes/python-import/corpus.txt` 에 있다.

| 이름 | 저장소 | 고른 이유 |
| --- | --- | --- |
| py-flask | pallets/flask | `src` 아래에 패키지를 두는 구조, 예제 프로젝트 3개 |
| py-pytest | pytest-dev/pytest | `src` 구조, 설정이 mypy 와 pyright 용으로 `src` 를 선언 |
| py-fastapi | fastapi/fastapi | 저장소 폴더에 패키지를 바로 두는 구조 |
| py-sqlalchemy | sqlalchemy/sqlalchemy | 설정이 소스 폴더 `lib` 를 선언 |
| py-django | django/django | 상대 import 가 많고 시험 폴더가 큼 |
| py-langchain | langchain-ai/langchain | 한 저장소에 패키지 22개 |
| py-home-assistant | home-assistant/core | `.py` 파일 약 2.1만 개, 설정이 pytest 용으로 패키지 폴더 셋을 선언 |

- 바깥 패키지는 설치하지 않았다. 내려받은 코드는 실행하지 않는다.

## 3. 결과

### 파일

| 저장소 | 프로젝트 | 대조한 파일 | Rust 에만 있음 | pyright 에만 있음 | 문법 오류 파일 | import 문 |
| --- | --- | --- | --- | --- | --- | --- |
| py-flask | 4 | 83 | 0 | 0 | 0 | 675 |
| py-pytest | 1 | 274 | 0 | 0 | 0 | 3,312 |
| py-fastapi | 1 | 1,239 | 0 | 0 | 0 | 4,314 |
| py-sqlalchemy | 1 | 681 | 0 | 0 | 0 | 18,710 |
| py-django | 1 | 2,941 | 1 | 0 | 1 | 12,062 |
| py-langchain | 22 | 2,680 | 0 | 1 | 0 | 13,424 |
| py-home-assistant | 5 | 21,176 | 0 | 0 | 0 | 191,390 |

### 연결 - 프로젝트별 뿌리

| 저장소 | 정답 연결 | 같음 | 빠짐 | pyright 는 못 푼 연결 | 잘못된 연결 | 빠진 연결 |
| --- | --- | --- | --- | --- | --- | --- |
| py-flask | 201 | 201 | 0 | 0 | 0.00% | 0.00% |
| py-pytest | 898 | 898 | 0 | 0 | 0.00% | 0.00% |
| py-fastapi | 1,854 | 1,854 | 0 | 0 | 0.00% | 0.00% |
| py-sqlalchemy | 5,865 | 5,865 | 0 | 0 | 0.00% | 0.00% |
| py-django | 10,278 | 10,278 | 0 | 0 | 0.00% | 0.00% |
| py-langchain | 6,055 | 6,055 | 0 | 0 | 0.00% | 0.00% |
| py-home-assistant | 130,005 | 130,005 | 0 | 0 | 0.00% | 0.00% |

### 연결 - 저장소 폴더만 뿌리

| 저장소 | 정답 연결 | 같음 | 빠짐 | pyright 는 못 푼 연결 | 잘못된 연결 | 빠진 연결 |
| --- | --- | --- | --- | --- | --- | --- |
| py-flask | 201 | 200 | 1 | 0 | 0.00% | 0.50% |
| py-pytest | 898 | 898 | 0 | 0 | 0.00% | 0.00% |
| py-fastapi | 1,854 | 1,854 | 0 | 0 | 0.00% | 0.00% |
| py-sqlalchemy | 5,865 | 5,865 | 0 | 0 | 0.00% | 0.00% |
| py-django | 10,278 | 10,278 | 0 | 0 | 0.00% | 0.00% |
| py-langchain | 6,052 | 3,911 | 2,141 | 0 | 0.00% | 35.38% |
| py-home-assistant | 130,005 | 130,004 | 1 | 0 | 0.00% | 0.00% |

- py-langchain 의 빠짐 2,141건은 한 패키지가 같은 저장소의 다른 패키지를 가져오는 import 다.
- py-sqlalchemy 는 이 표에서도 빠짐이 없다. 두 규칙 모두 설정이 선언한 `lib` 를 읽기 때문이다.
    - 선언을 읽지 않고 처음 쟀을 때는 `sqlalchemy` 로 시작하는 import 2,058건을 양쪽 다 풀지 못했다.

### 정답에서 세지 않은 연결

| 저장소 | 이름이 같은 폴더로 잘못 이은 것 | `import *` 로만 이어진 것 |
| --- | --- | --- |
| py-sqlalchemy | 4 | 13 |
| py-django | 7 | 36 |
| py-langchain | 19 | 0 |
| py-home-assistant | 1,019 | 0 |

나머지 저장소는 둘 다 0건이다.

**이름이 같은 폴더로 잘못 이은 것(1,049건)**

- pyright 는 못 푼 import 를 마지막에 그 파일의 폴더와 위 폴더들에서 같은 이름으로 다시 찾는다. pyright 문서의 6번 규칙이다.
- 바깥 패키지를 설치하지 않았으므로, 그 패키지와 이름이 같은 저장소 폴더나 파일로 이어진다.
    - 예: `homeassistant/components/accuweather/` 안의 파일이 바깥 패키지 `accuweather` 를 가져오는데, pyright 는 이것을 그 폴더 자신으로 잇는다.
- 따로 실험해 확인했다. 같은 이름의 패키지를 탐색 경로에 두면 pyright 는 저장소 폴더 대신 그 패키지로 잇는다.
- py-home-assistant 의 1,019건에 걸린 이름은 214개다. 그중 206개가 그 저장소의 바깥 패키지 목록(`requirements_all.txt`)에 있다.
    - 나머지 8개는 이름으로 찾지 못했다. 배포 이름과 import 이름이 다른 패키지인지는 확인하지 않았다.
- 세지 않는 조건: Rust 쪽이 못 푼 import 의 첫 이름이, 그 파일의 폴더나 위 폴더 바로 아래에 있는 대상의 이름과 같을 때.

**`import *` 로만 이어진 것(49건)**

- pyright 는 `from 패키지 import *` 를 그 패키지 폴더의 모든 모듈로 잇는다. Rust 쪽은 패키지 파일 하나로만 잇는다.

### 그 밖에 센 것

| 저장소 | 파일 위치로 직접 푼 상대 import 연결 | 뿌리를 놓쳤을 수 있는 import |
| --- | --- | --- |
| py-flask | 0 | 3 |
| py-sqlalchemy | 1 | 0 |
| py-django | 8 | 3 |
| py-home-assistant | 0 | 32 |

- 파일 위치로 직접 푼 것 9건: 부품은 파일의 모듈 이름을 거쳐 상대 import 를 푼다. 폴더나 파일 이름이 Python 이름이 될 수 없으면 못 푼다.
    - py-django 의 `tests/async/` 폴더(`async` 는 예약어), py-sqlalchemy 의 하이픈이 든 파일 이름이 그랬다.
- 뿌리를 놓쳤을 수 있는 import 38건: 양쪽 다 못 풀었고, 첫 이름이 뿌리로 잡지 못한 폴더 바로 아래에 있다.
    - py-flask 의 3건은 시험 코드가 실행 중에 탐색 경로에 넣는 폴더(`tests/test_apps`)다.
- 같은 이름이 다른 프로젝트 둘 이상에 있어 확정하지 않은 연결은 7개 저장소 모두 0건이다.

## 4. 대조 장치가 어긋남을 잡는지

- 뿌리 규칙을 저장소 폴더만으로 바꾸면 py-langchain 에서 2,141건이 빠짐으로 잡힌다.
- 선언한 소스 폴더를 읽기 전에는 py-sqlalchemy 에서 2,058건이 못 푼 import 로 잡혔다.
- 상대 import 를 파일 위치로 풀기 전에는 py-django 에서 8건이 빠짐으로 잡혔다.

## 5. 말할 수 있는 것과 없는 것

말할 수 있는 것은 이렇다.

- 저장소 폴더만 받아 Rust 로 만든 Python import 연결이 이 저장소 7개에서 pyright 1.1.414 와 같은 파일을 가리켰다.
- 여러 패키지가 든 저장소에서는 프로젝트별 뿌리가 있어야 한다.

말할 수 없는 것은 이렇다.

- 뿌리 규칙이 맞는지. 같은 뿌리를 양쪽에 줬으므로, 이 측정이 독립으로 본 것은 "뿌리가 주어졌을 때 같은 파일로 푸는가"다.
- 설치된 바깥 패키지로 가는 연결. 설치하지 않았다.
- 설치한 상태의 pyright 와 같은지. 위 1,049건은 설치하면 사라진다고 보고 뺐다. 실험 한 건과 이름 대조로 뒷받침했을 뿐 저장소 전체를 설치해 확인하지는 않았다.
- import 문 하나하나가 같은지. 파일별 대상 집합으로 견줬다.
- 실행 중에 탐색 경로를 바꾸는 코드, 설치 도구가 만드는 경로 파일, 여러 뿌리에 걸친 이름 공유 패키지.
- 선언을 읽지 않은 빌드 도구(hatch, poetry, uv, maturin, pdm)의 소스 폴더 설정. 시험 자료에 없었다.
- 부품이 위 폴더에서 다시 찾아 이은 연결이 몇 건인지. 따로 세지 않았다.
- Python 판에 따른 차이. 부품은 기본값(3.11)을, pyright 는 이 장비의 Python(3.14.3)을 기준으로 삼았다. 표준 라이브러리 모듈의 있고 없음만 달라진다.
- 다른 저장소에서도 같을지. 7개는 표본이다.

부품에 대해 알게 된 것은 이렇다.

- `ty_module_resolver` 는 0.0.x 판이고 저장소 객체(salsa)를 호출하는 쪽이 만들어 줘야 한다. 이 시제품에서 그 준비 코드는 약 40줄이다.
- 프로젝트마다 탐색 경로를 다르게 주는 기능이 부품에 있다. 프로젝트별 뿌리를 그것으로 구현했다.

속도는 이 시제품의 관문이 아니다. 참고로 py-home-assistant 의 파일 21,176개를 찾고, 읽고, import 를 뽑고, 두 규칙으로 푸는 데 약 6초가 걸렸다. 한 번에 한 파일씩 처리했고 저장은 들어 있지 않다. pyright 쪽은 7개 저장소에 약 6분 30초가 걸렸다.

## 6. 설계에 주는 것

- 뿌리는 프로젝트별로 잡는다. 자기 프로젝트의 뿌리가 먼저다(`design.md` 3절).
- `__init__.py` 가 있는 폴더의 `setup.py` 는 프로젝트 표지가 아니다. 그 패키지의 `setup` 모듈이다.
- 상대 import 는 부품이 못 풀면 파일 위치로 푼다.
- 못 푼 import 를 위 폴더에서 같은 이름으로 다시 찾아 잇지 않는다. 바깥 패키지와 이름이 같은 폴더로 잘못 이어진다.
    - 부품의 같은 종류 동작은 패키지가 아닌 폴더만 본다. 이 측정에서 그 때문에 생긴 잘못된 연결은 없었다.
- `import a.b.c` 가 `a` 와 `a.b` 로도 이어지는지는 응답 형식을 정할 때 다시 본다. 지금은 pyright 가 세는 방식을 따랐다.

## 7. 다시 돌리는 법

```sh
cd prototypes/python-import
sh ../import-resolve/fetch-corpus.sh "$PWD/../../.corpus" "$PWD/corpus.txt"   # 공개 저장소 받기 (약 500MB)
(cd baseline && npm install --ignore-scripts)                                 # 정답 쪽 pyright 1.1.414
sh run.sh                                                                     # Rust 로 풀기, pyright 돌리기, 대조
```

- 표는 화면에 나온다. 어긋난 사례와 세지 않은 연결은 `out/<이름>.diff.txt` 에 남는다.
- 필요한 것: node, cargo.

## 참고

- Rust 쪽: `prototypes/python-import/src/main.rs`
- 정답 쪽: `prototypes/python-import/baseline/truth.mjs`
- 대조: `prototypes/python-import/compare.mjs`
- pyright 가 못 푼 import 를 위 폴더에서 다시 찾는다는 근거: pyright 저장소 `docs/import-resolution.md` 의 6번 "attempt to import a module from the same directory as the importing file and parent directories that are also children of the root workspace"
- 부품이 위 폴더에서 다시 찾는 범위의 근거: `ty_module_resolver` 0.0.24 `src/resolve.rs` 의 `absolute_desperate_search_paths` 설명 "all ancestor directories that don't contain an `__init__.py(i)`"
