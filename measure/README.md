# galpi benchmarks

These are project measurements from December 2026. Corpus names and pinned commits are in [measure/corpus](corpus/).

## Imports and bare calls

Measured on 2026-12-11 through 2026-12-19. Bare calls have the form `f()`.

| Measured | TypeScript<br>JavaScript | Python | Go | Java |
| --- | ---: | ---: | ---: | ---: |
| Ground truth | TypeScript compiler | pyright | `go/types` | `javac` |
| Public repositories | 6 | 7 | 6 | 4 |
| Imports, wrong links | at most 0.64% | 0.00 to 0.25% | 0.00% | 0.00% |
| Imports, missed links | at most 0.11% | 0.00 to 0.50% | 0.00% | 0.00% |
| Bare calls `f()`, wrong links | at most 0.80% | at most 0.29% | 0.00% | at most 0.29% |
| Bare calls `f()`, missed links | at most 1.55% | at most 0.59% | 0.00% | at most 22.84% |

The recorded import targets were at most 1% wrong links and 2% missed links.

- Go compares files that both sides read. Counting the 11 etcd symbolic links as missed would make its import miss rate 0.76%.
- The Java table covers gson, junit, rxjava, and netty. The oracle lacks library types for spring-petclinic and commons-lang. Counting the 99 unresolved netty imports as wrong would make its import error rate 0.54%.
- The Java bare-call error metric counts 117 confirmed links at sites the oracle could not resolve. Excluding them leaves two links the oracle resolves outside the repository. That rounds to 0.00% across the measured set.

## Call links across tools

Each cell shows the range across repositories as **missed links / wrong links**. A link counts once per calling file and target definition. A missed link is an oracle link the tool did not find. The wrong-link denominator covers the tool links that the oracle can judge right or wrong. Galpi contributes confirmed links, so unresolved calls count as missed when the oracle supplies a target. All tools ran with default settings. Gortex ran without a language server and dependencies were absent.

| Language (repositories) | galpi | CodeGraph<br>1.6.7 | Gortex<br>v0.64.13 | Madar<br>0.33.1 |
| --- | --- | --- | --- | --- |
| TypeScript (6) | 0.00–10.56% / 0.00–0.07% | 0.00–16.11% / 0.00–6.63% | 6.29–29.40% / 0.60–20.27% | 14.72–84.59% / 0.34–2.68% |
| Python (6) | 0.97–16.35% / 0.00–0.35% | 5.59–29.48% / 0.53–3.41% | 15.86–57.60% / 10.67–21.78% | 67.17–83.94% / 3.81–8.87% |
| Go (6) | 0.19–2.42% / 0.00% | 2.99–10.72% / 0.38–3.10% | 3.55–33.91% / 7.86–28.16% | 24.67–57.74% / 1.71–7.50% |
| Java (4) | 6.03–20.69% / 0.00–0.07% | 9.41–18.43% / 3.00–6.71% | 23.17–47.30% / 23.58–26.75% | 85.48–95.11% / 11.21–53.26% |

- **TypeScript** used TypeScript 6.0.3 on 2026-12-12 with nest, immich, outline, vue-core, vscode, and shadcn-admin. Gortex and Madar have no vscode result.
- **Python** used pyright 1.1.414 on 2026-12-13 with flask, pytest, fastapi, sqlalchemy, django, and langchain.
- **Go** used `go/types` with cobra, gin, caddy, hugo, etcd, and prometheus. Other tools ran on 2026-12-16 and Galpi ran on 2026-12-17.
- **Java** used JDK 21's `javac` on 2026-12-18 and 2026-12-19 with gson, junit, rxjava, and netty.

### Go and Java compiler checks

In six Go repositories, Galpi found all 37,822 bare-call links and all 20,870 calls through package names. It found 65,339 of 66,937 method links (97.61%). The check found zero wrong links in those groups.

In six Java repositories, Galpi found all but three of 590,508 call sites. The three were in a file with NUL bytes. All 40,132 definitions referenced by the oracle matched in name and line range, and all 42,705 in-repository imports matched. The four repositories in the comparison table account for 95,372 of 105,424 bare-call links (90.47%) and 176,077 of 217,280 links through a receiver (81.04%). The oracle's target was among the candidates for 41,203 unresolved receiver links. Galpi's confirmed results included 750 sites the oracle could not resolve and 57 netty links that the oracle resolved outside the repository. The check found zero confirmed links to a different in-repository definition.

## Indexing and refresh

These are medians from an Apple M4 with 24 GB of memory on macOS 15.6. The Outline and VS Code tests ran on 2026-12-12 to 2026-12-13, with Galpi as of 2026-12-13. For Netty, other tools ran on 2026-12-18 and Galpi on 2026-12-19 on the same machine. Edit-to-answer time was measured with the server running.

| Repository (files) | Measured | galpi | CodeGraph<br>1.6.7 | Gortex<br>v0.64.13 | Madar<br>0.33.1 |
| --- | --- | ---: | ---: | ---: | ---: |
| outline (2,560) | First index (ms) | 2,665 | 5,939 | 25,382 | 14,393 |
| | Peak memory (MB) | 43.1 | 1,629 | 3,494 | 2,387 |
| | Index size (MB) | 17.5 | 119 | 726 | 69.5 |
| | Edit to answer (ms) | 69.0 | 1,124 | 221 | 18,456 |
| vscode (16,907) | First index (ms) | 49,454 | 187,876 | over 900 s cap | failed (SIGABRT) |
| | Peak memory (MB) | 290 | 7,760 | - | - |
| | Index size (MB) | 406 | 2,577 | - | - |
| | Edit to answer (ms) | 68.4 | 32,352 | - | - |
| netty (3,686) | First index (ms) | 6,650 | 11,590 | 117,169 | 9,177 |
| | Peak memory (MB) | 253 | 2,415 | 4,373 | 2,084 |
| | Index size (MB) | 53.3 | 345 | 1,880 | 104 |
| | Edit to answer (ms) | 85.3 | 1,888 | 221 | not measured |

Madar's Netty queries timed out during edit measurement. On two of five further Java repositories Madar indexed faster than Galpi. It took 2.1 s versus 3.9 s on commons-lang and 3.6 s versus 5.2 s on junit. The published performance measurements cover the Apple M4 setup. Linux container runs covered tests and installation.

## Agent pilot and response size

The 2026-12-14 pilot used Claude Code 2.1.346 and `claude-sonnet-5-5` on two SWE-bench Verified tasks. The graph tool was called in 0 of 16 sessions when the prompt omitted tool guidance and in 24 of 24 sessions when the prompt added a sentence about the tool. The pilot checked whether agents used the tools. Comparing costs and pass rates calls for a larger sample.

In a separate 20-name comparison on 2026-12-14, Galpi's combined response was smaller than CodeGraph 1.6.7's `codegraph_explore` responses, and Galpi's response was larger for 12 individual names. That run used an earlier Galpi response format.

## Reproduce the measurements

Run from the Galpi repository root. [fetch-corpus.sh](fetch-corpus.sh) downloads the pinned source archives. The corpus is input for static analysis.

- [quality.sh](quality.sh) compares import resolution. Its header lists the language flags and compiler dependencies.
- [calls.sh](calls.sh) builds the tool and compares call links with the compiler or language server. Its header covers `PYTHON=1`, `GO=1`, `JAVA=1` and `TRUTH=keep`.
- [others.sh](others.sh) compares links from the other tools against the same oracle. Run `calls.sh` for the same language first.
- [perf.sh](perf.sh) measures indexing, query latency, size, and edit reflection on macOS and Linux. It writes Markdown and JSON results.
- [gate.sh](gate.sh) runs an interleaved A/B performance and row-level index-parity (`same-index.py`) regression gate comparing a candidate binary (`GALPI`) against a baseline (`GALPI_BASE`). It powers `.github/workflows/perf-gate.yml`.
- [worktree.sh](worktree.sh) measures git worktree index seeding, copy-on-write private blocks (macOS APFS) vs full allocated blocks (Linux non-CoW), live server startup, and graph parity (`galpi calls` and `galpi edges`) across TypeScript, Python, Go, and Java repositories.
- [bulk-git.sh](bulk-git.sh) measures CLI and live MCP recovery under 50/200/500-file mixed `git checkout` branch switches (modify, delete, add, rename) and 2,000-file ignored-folder event floods (`.git`, `node_modules`, `target`), checking graph parity after each switch.
- [stress.sh](stress.sh) runs an 8-server concurrent cold-init race and an 8-client read/write storm with cursor pagination, continuous file edits, and periodic CLI `galpi index` runs, tracking SQLite lock errors, latency percentiles, WAL size, RSS drift, open FDs, and final graph parity.

For a TypeScript call-link run on Outline, prepare the corpus and pinned compiler first.

```sh
sh measure/fetch-corpus.sh
npm ci --prefix measure/truth-ts --ignore-scripts
ONLY=outline sh measure/calls.sh
```

For a side-by-side run, set `CODEGRAPH`, `GORTEX`, and `MADAR` to the paths of the versions in the table. The performance script also takes `GALPI`.

```sh
sh measure/others.sh target/measure-others outline
GALPI=target/release/galpi sh measure/perf.sh target/perf outline
```

The scripts keep indexes and reports outside the pinned source archives. `perf.sh` warms the file cache, repeats indexing in rotating tool order, and records the machine load alongside the results.
