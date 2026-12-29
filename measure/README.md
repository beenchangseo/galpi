# galpi benchmarks

Measured on 2026-12-23 with galpi 0.3.0 unless a section says otherwise. Corpus names and pinned commits are in [measure/corpus](corpus/). The numbers of 0.2.1, with Madar 0.33.1 among the tools, are in [that release's file](https://github.com/beenchangseo/galpi/blob/v0.2.1/measure/README.md).

## Call links across tools

The compiler or type checker of each language says which definition every call goes to. A link says that a file calls a definition, and counts once per calling file and definition.

- **Missed** is the share of the compiler's links that the tool does not have.
- **Wrong** is the share of the tool's links that go to another definition or to something defined outside the repository. Links at calls the compiler could not resolve are left out, since nothing says whether they are right.

Each cell is **missed / wrong** in percent, from the best repository to the worst.

| Language (repositories) | galpi 0.3.0 | CodeGraph<br>1.6.7 | SpannerCG<br>0.1.19 | Gortex<br>v0.64.14 |
| --- | --- | --- | --- | --- |
| TypeScript, JavaScript (5) | 0.00–0.56 / 0.00–0.45 | 0.00–13.07 / 0.00–2.00 | 9.55–35.00 / 0.86–28.01 | 6.29–30.12 / 0.60–17.00 |
| Python (5) | 0.00–0.11 / 0.05–0.40 | 5.59–29.48 / 0.53–3.41 | 13.01–52.55 / 12.27–30.81 | 15.86–57.60 / 12.66–21.78 |
| Go (6) | 0.00–1.06 / 0.00 | 2.99–10.72 / 0.38–3.10 | 2.06–57.04 / 7.09–31.13 | 3.55–33.91 / 7.86–28.27 |
| Java (6) | 0.00–0.04 / 0.00–0.30 | 1.37–18.43 / 0.00–6.71 | 5.48–43.39 / 2.13–31.03 | 5.48–47.30 / 8.39–32.01 |
| Rust (6) | 0.00–8.42 / 0.00–0.53 | 2.42–38.09 / 1.63–16.07 | 15.32–56.18 / 19.23–51.19 | 15.32–53.68 / 12.13–35.34 |
| Median of the 28 | 0.03 / 0.04 | 10.37 / 2.09 | 31.30 / 22.18 | 28.18 / 20.34 |

<details>
<summary>Every repository</summary>

| Repository | Links | galpi | CodeGraph | SpannerCG | Gortex |
| --- | ---: | ---: | ---: | ---: | ---: |
| outline | 15,420 | 0.56 / 0.00 | 8.22 / 1.90 | 23.96 / 16.50 | 29.40 / 8.35 |
| vue-core | 4,363 | 0.16 / 0.00 | 5.43 / 2.00 | 17.01 / 14.72 | 6.69 / 8.18 |
| nest | 12,524 | 0.06 / 0.06 | 11.69 / 1.12 | 35.00 / 28.01 | 14.84 / 8.98 |
| shadcn-admin | 890 | 0.00 / 0.00 | 0.00 / 0.00 | 9.55 / 0.86 | 6.29 / 0.60 |
| immich | 9,031 | 0.00 / 0.45 | 13.07 / 0.58 | 31.26 / 23.33 | 30.12 / 17.00 |
| flask | 501 | 0.00 / 0.39 | 5.59 / 1.05 | 23.95 / 18.42 | 27.54 / 14.79 |
| pytest | 3,613 | 0.03 / 0.05 | 7.92 / 2.18 | 13.01 / 18.75 | 15.86 / 13.60 |
| fastapi | 3,182 | 0.03 / 0.06 | 29.48 / 0.53 | 52.55 / 12.27 | 21.75 / 21.78 |
| django | 20,350 | 0.04 / 0.18 | 7.78 / 2.65 | 33.72 / 26.03 | 23.68 / 12.66 |
| sqlalchemy | 22,916 | 0.11 / 0.40 | 23.22 / 3.41 | 40.22 / 30.81 | 57.60 / 21.45 |
| cobra | 535 | 0.00 / 0.00 | 2.99 / 0.38 | 2.06 / 7.09 | 3.55 / 7.86 |
| gin | 974 | 0.00 / 0.00 | 3.70 / 3.10 | 14.37 / 16.52 | 19.40 / 20.06 |
| caddy | 4,140 | 0.02 / 0.00 | 8.50 / 1.64 | 23.89 / 19.21 | 23.31 / 23.64 |
| hugo | 10,174 | 0.07 / 0.00 | 10.02 / 0.76 | 29.75 / 15.84 | 27.66 / 20.62 |
| etcd | 11,789 | 1.06 / 0.00 | 6.34 / 0.85 | 57.04 / 31.13 | 33.91 / 28.27 |
| prometheus | 14,023 | 0.00 / 0.00 | 10.72 / 1.60 | 34.26 / 21.04 | 33.52 / 23.69 |
| petclinic | 146 | 0.00 / 0.00 | 1.37 / 0.00 | 5.48 / 2.13 | 5.48 / 8.39 |
| gson | 3,284 | 0.00 / 0.03 | 9.41 / 3.00 | 25.21 / 19.26 | 23.17 / 26.28 |
| commons-lang | 8,170 | 0.01 / 0.04 | 12.40 / 4.43 | 38.97 / 31.03 | 42.37 / 32.01 |
| junit | 14,411 | 0.00 / 0.30 | 18.43 / 6.71 | 35.21 / 26.08 | 47.30 / 23.58 |
| rxjava | 35,118 | 0.00 / 0.00 | 15.70 / 5.07 | 43.39 / 24.60 | 37.26 / 25.61 |
| netty | 60,324 | 0.04 / 0.07 | 16.98 / 4.34 | 37.34 / 26.80 | 40.98 / 26.75 |
| fd | 248 | 0.00 / 0.00 | 2.42 / 1.63 | 15.32 / 19.23 | 15.32 / 12.13 |
| ripgrep | 2,335 | 0.26 / 0.09 | 15.29 / 4.59 | 31.35 / 30.36 | 28.69 / 16.47 |
| serde | 1,066 | 6.29 / 0.30 | 38.09 / 16.07 | 46.90 / 31.22 | 49.81 / 32.96 |
| helix | 4,906 | 8.42 / 0.22 | 10.95 / 9.49 | 27.54 / 36.20 | 28.76 / 19.96 |
| tokio | 8,874 | 4.62 / 0.53 | 32.80 / 11.23 | 56.18 / 51.19 | 53.68 / 35.34 |
| rust-analyzer | 34,338 | 5.12 / 0.11 | 16.75 / 12.71 | 40.14 / 39.54 | 45.59 / 26.93 |

</details>

By the form of the call, over the same repositories:

| Call | galpi | CodeGraph | SpannerCG | Gortex |
| --- | --- | --- | --- | --- |
| `f()` | 0.00–7.66 / 0.00–1.19 | 0.00–23.78 / 0.00–19.88 | 2.58–54.49 / 0.00–58.61 | 0.00–55.57 / 0.00–33.38 |
| `x.f()` | 0.00–10.99 / 0.00–0.62 | 0.30–48.68 / 0.00–23.17 | 0.30–67.38 / 2.15–79.73 | 0.91–59.61 / 7.04–50.55 |
| `pkg.f()`, `module::f()` (Go, Rust) | 0.00–1.53 / 0.00–1.08 | 0.00–59.62 / 0.00–2.34 | 0.00–99.84 / 0.00–98.54 | 0.00–71.33 / 0.00–37.74 |
| `new T()` (Java) | 0.00 / 0.00 | 0.00–16.70 / 0.00–1.91 | 3.33–30.43 / 0.00–2.49 | 0.00–19.69 / 0.00–13.14 |
| `<Tag />` (TypeScript) | 0.00 / 0.00 | 0.00 / 0.00 | 0.00–100.00 / 0.00–20.37 | 0.00–100.00 / 0.00–10.96 |
| A variable that holds a function | 0.00 / 0.00 | 0.00–33.99 / 0.00 | 0.00–97.18 / 0.00 | 1.74–100.00 / 0.00 |

**Conditions**

- The rules of galpi were written while looking at what it missed in these 28 repositories. How it does on code nobody looked at is in the next section.
- The compilers are TypeScript 6.0.3, pyright 1.1.414, Go's `go/types`, the `javac` of JDK 21, and rust-analyzer. For Go, Java and Rust they had the modules, jars and crates the build files name. For TypeScript and Python no package was installed, so calls on types from outside are unresolved there.
- The tools had no dependency installed in any language.
- Every tool ran with its default settings on its own copy of the repository. Gortex ran without a language server. SpannerCG kept its graph on the machine, without a Spanner instance.
- galpi contributes the calls it confirms. A call it leaves unconfirmed counts as missed. Gortex marks part of its links as certain. Those alone are wrong less often and missed more often: 0.00–21.22% wrong with a median of 4.39%, 12.35–73.37% missed.
- nest counts once, with its own packages linked so that the compiler can resolve them (`nest-linked`).
- vscode (17,044 files) was measured with galpi alone. 744,494 of its 745,413 calls `x.f()` and 628,346 of its 628,495 calls `f()` lead to the definition the compiler names.

**Where another tool has the better number**

These are all the cases in which one of the three has a lower number in one repository and one form of call.

- helix, `x.f()`: galpi misses 10.99% and CodeGraph 10.66%. Many of those receivers are values that a `macro_rules!` of another file returns, which galpi does not follow. CodeGraph takes a method of that name, and 12.26% of its links there are wrong against 0.19%.
- immich, `f()`: 1.19% of galpi's links count as wrong and 0.41% of CodeGraph's. Most of these 39 links go to functions in an array of objects, called through the loop variable. The compiler names one of them, since their types are identical, and galpi names them all.

In etcd, all 125 missed links are in files that are symbolic links, which galpi does not index.

### Against 0.2.1

The same 307,645 links of the 28 repositories, missed / wrong in percent:

| Language (repositories) | galpi 0.2.1 | galpi 0.3.0 |
| --- | --- | --- |
| TypeScript, JavaScript (5) | 0.00–10.29 / 0.00–0.05 | 0.00–0.56 / 0.00–0.45 |
| Python (5) | 0.97–7.86 / 0.00–0.23 | 0.00–0.11 / 0.05–0.40 |
| Go (6) | 0.19–2.42 / 0.00 | 0.00–1.06 / 0.00 |
| Java (6) | 1.37–15.18 / 0.00–0.07 | 0.00–0.04 / 0.00–0.30 |
| Rust (6) | 12.10–45.08 / 0.00–1.06 | 0.00–8.42 / 0.00–0.53 |
| Median of the 28 | 3.20 / 0.02 | 0.03 / 0.04 |
| All links together | 11.30 / 0.14 | 0.96 / 0.13 |

0.3.0 finds 304,693 of the links where 0.2.1 found 272,885. The number of wrong links hardly changed (391, before 395), but they are spread differently: the share rose in seven repositories, most in immich (0.00 to 0.45%), flask (0.00 to 0.39%, two links) and junit (0.03 to 0.30%).

## Repositories the rules were not written against

Rules written while looking at a repository fit that repository. These five, one for each language, are those nobody looked at while writing the rules of 0.3.0. The list was fixed before the measurement, all five are shown, and no rule was changed after seeing the result. The cells are missed / wrong in percent as above.

| Repository | Language | Links | galpi | CodeGraph | SpannerCG | Gortex |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| typeorm | TypeScript | 19,316 | 0.05 / 0.01 | 18.32 / 1.92 | 19.03 / 17.05 | 30.45 / 10.15 |
| langchain | Python | 11,950 | 0.36 / 0.26 | 6.74 / 2.26 | 25.62 / 15.68 | 33.06 / 10.67 |
| traefik | Go | 5,497 | 0.00 / 0.00 | 5.26 / 1.44 | 16.88 / 26.80 | 17.39 / 26.72 |
| mybatis-3 | Java | 8,383 | 0.06 / 0.00 | 16.35 / 3.48 | 28.64 / 21.36 | 29.36 / 14.17 |
| clap | Rust | 2,517 | 6.99 / 0.04 | 11.08 / 4.98 | 26.62 / 25.75 | 24.20 / 14.11 |

- typeorm, traefik, mybatis-3 and clap were never measured before. langchain was in the tables of 0.2.1, and was measured again only after the rules of 0.3.0 for Python were finished.
- `x.f()` alone: galpi misses 0.00–7.92% with 0.00–0.76% wrong, CodeGraph 6.11–42.66% with 2.79–7.48%, SpannerCG 26.18–42.53% with 24.53–44.65%, Gortex 24.90–60.84% with 14.91–45.47%.
- In one case another tool has the lower number: of the links Gortex marks as certain, 0.73% are wrong for `x.f()` in langchain, against 0.76% of galpi's. Those links miss 41.84% there and galpi's miss 1.06%.
- 153 of the 176 links galpi misses in clap are in files that build a command with clap's own macros (`command!`, `arg!`). galpi does not know what a macro of another file returns.
- Versions, compilers and conditions are those of the tables above. The commits are in [unseen.txt](corpus/unseen.txt).

## Imports

| Measured | TypeScript | Python | Go | Java | Rust |
| --- | ---: | ---: | ---: | ---: | ---: |
| Repositories | 5 | 7 | 6 | 6 | 6 |
| Wrong | 0.00–0.68% | 0.00–0.25% | 0.00% | 0.00% | 0.00–1.89% |
| Missed | 0.00–0.04% | 0.00–0.25% | 0.00% | 0.00% | 0.00–1.50% |

- immich is measured with its workspace packages linked. Without the links the compiler cannot resolve the imports between them, and 4.07% of galpi's would count as wrong.
- The compiler could not resolve 99 imports of netty. Counting them as wrong gives 0.54%.
- etcd has 16 imports in files that are symbolic links. Counting them as missed gives 0.76%.

## Questions beyond callers

New in 0.3.0. The answers were compared with the same compiler links, for definitions and pairs picked at random. The outline numbers of `impact` and `A -> B` are from 0.3.1 (2026-12-24), which follows calls through a wrapper. In five other TypeScript repositories that changes the numbers by 0.1 points at most. The scripts for this section and the next are not in this repository yet.

| Question | Sample | Result |
| --- | --- | --- |
| `show: "calls"`: what a definition calls | 300 definitions in each of 14 repositories | 99.8–100% of the targets listed are the compiler's, and 98.3–100% of the compiler's are listed |
| `show: "impact"`: who reaches it, at any distance | 195 to 300 definitions in each of 14 repositories | 97.2–100% of the callers listed are reached by the compiler's links too, but 91.2% in outline. 99.6–100% of the compiler's are listed |
| `A -> B`: a way from one to the other | about 100 connected pairs in each of 14 repositories | a way is found for 1,307 of 1,308 pairs in 13 repositories and for 99 of 100 in outline. In 4 of the ways one call is not among the compiler's |
| The words of a name in another order | 349 definitions in six repositories | the definition comes first for 80% and is among the first ten for 97% |
| `diff`: what an edit touched | 215 edits in outline | every edited definition is named, and no other |
| `diff`: what still calls a removed definition | 180 functions and 180 methods removed in each of five repositories | every removed definition is named, and no other. Of the calls left behind 1,844 of 1,854 are listed for functions and 1,330 of 1,352 for methods |
| `not read:`: `.vue` and `.svelte` files that import a definition | every definition of immich, directus and elk (0.3.1) | all 3,269 are named, and one that imports another definition of the same name |
| A field or property (`Order.status`): where it is written, read and called | 150 property names in each of six repositories (0.3.2) | in five, 0.5–1.7% of the compiler's places are missed and 0–0.5% of those listed are of another declaration. In vue-core 13.6% are missed and none is wrong |
| The same for fields of Go, Java, Rust and Python | 150 names in each of 23 repositories and of four that were not looked at before (0.4.0) | per language, 0.2–1.7% of the checker's places are missed and 0–0.1% of those listed are of another declaration. In the four not looked at, 0–0.8% and 0–0.8% |
| `show: "cycles"`: files that import each other | seven repositories | the same groups as the compiler or parser finds, but for one extra file in sqlalchemy |

- Of the callers `impact` lists beyond the compiler's, two contradict it (both in django). For the others the compiler resolved nothing at the call.
- After a removal, a call counts as listed when its line is named or its file is named as still importing the function. Of the calls listed as finding no definition, 3,084 of 3,112 were calls of the removed function. Calls of a removed method are listed as unconfirmed, together with other calls of the same name: 2,194 of 3,003 were calls of that method. 202 more calls of removed methods reach another definition afterwards, such as the method of a base class, and are not listed. The 10 missing calls of functions are in ripgrep, where a re-export gives the function another name. 21 of the 22 missing calls of methods are in ripgrep too.
- nest is counted with its packages linked. Without them the compiler has no targets for calls between its packages, and 41% of the callers listed could not be judged.
- outline wraps most of its components (`export default observer(Avatar)`). 0.3.0 did not follow that: it listed 68.4% of the compiler's callers there and found a way for 80 of the 100 pairs. Of the 603 callers 0.3.1 lists beyond the compiler's, 599 are reached through components made with `styled(ListItem)` and the like. Such a component draws the one it is given, but the compiler does not connect the two. The other four go through a component with a cast (`observer(TableViewInner) as typeof TableViewInner`).
- Asked directly for the 221 functions of outline that are called through a wrapper, 0.3.1 names 528 of the 542 files that call them, and 0.3.0 named 108.
- The files behind `not read:` were compared with a script that resolves their imports, not with a compiler. In elk, where Nuxt imports by itself, the answers name 472 more for calls and tags without an import. Of 45 of them picked at random all were right.

### Fields and properties

Measured on 2026-12-25 with 0.3.2. [properties-truth.mjs](properties-truth.mjs) asks the TypeScript compiler for the declarations of every property at every place, [properties-compare.mjs](properties-compare.mjs) picks 150 names by hash and compares. A place counts as missed if galpi does not say which declaration it belongs to, and it then lists the place as one of a type that is not known. None of the places was left out of the answers.

| Repository | Places the compiler decides | Missed | galpi's own | Wrong | Middle / slowest answer |
| --- | ---: | ---: | ---: | ---: | ---: |
| immich | 6,678 | 0.48% | 6,769 | 0.37% | 42 / 584 ms |
| nest | 2,463 | 0.65% | 3,236 | 0.53% | 24 / 283 ms |
| typeorm | 5,541 | 1.14% | 5,862 | 0.12% | 42 / 461 ms |
| outline | 5,943 | 1.45% | 5,945 | 0.52% | 35 / 815 ms |
| shadcn-admin | 803 | 1.74% | 1,055 | 0.00% | 3 / 45 ms |
| vue-core | 1,519 | 13.63% | 1,779 | 0.00% | 22 / 177 ms |

- typeorm and vue-core were added after the rules were written. One rule was changed after looking at them: a literal passed where its own type is inferred declares its properties itself.
- Not counted: places the compiler gives no declaration for, and keys of object literals written for no type, which declare the property themselves. A key of a literal in a list counts as right if galpi names that key and the compiler the same key of the literal before it.
- Of the 207 places missed in vue-core, 93 are `h(Teleport, { to: … })`, where the overload decides what the literal is written for, 36 are declared under a computed name (`[LifecycleHooks.BEFORE_UNMOUNT]`), and 24 are read from `this` in a component's options.

Fields of Go, Java, Rust and Python were measured on 2026-12-29 with 0.4.0, in the same way. The checker of each language says which declaration a place belongs to: go/types ([truth-go.sh](truth-go.sh)), javac ([truth-java.sh](truth-java.sh)), rust-analyzer ([truth-rust.sh](truth-rust.sh)) and pyright ([calls-truth.py](calls-truth.py) with `fields`). The last repository of each language was not looked at while the rules were written and was measured once.

| Repository | Places the checker decides | Missed | galpi's own | Wrong | Middle / slowest answer |
| --- | ---: | ---: | ---: | ---: | ---: |
| cobra | 2,136 | 0.37% | 2,128 | 0.00% | 17 / 43 ms |
| gin | 1,704 | 0.53% | 1,695 | 0.00% | 14 / 59 ms |
| caddy | 4,470 | 0.00% | 4,472 | 0.00% | 18 / 115 ms |
| etcd | 7,878 | 0.58% | 7,832 | 0.00% | 17 / 159 ms |
| prometheus | 18,916 | 0.30% | 18,860 | 0.00% | 95 / 557 ms |
| hugo | 30,542 | 0.01% | 30,541 | 0.00% | 45 / 207 ms |
| traefik (not looked at) | 37,322 | 0.00% | 37,324 | 0.00% | 45 / 640 ms |
| petclinic | 296 | 0.00% | 298 | 0.00% | 1 / 40 ms |
| gson | 2,243 | 0.04% | 2,242 | 0.04% | 11 / 119 ms |
| commons-lang | 2,403 | 0.00% | 2,407 | 0.17% | 21 / 235 ms |
| junit | 1,627 | 0.12% | 1,625 | 0.31% | 13 / 161 ms |
| rxjava | 7,502 | 0.00% | 7,502 | 0.00% | 46 / 510 ms |
| netty | 2,804 | 1.64% | 2,758 | 0.11% | 26 / 510 ms |
| mybatis (not looked at) | 4,439 | 0.00% | 4,439 | 0.00% | 11 / 83 ms |
| fd | 391 | 0.00% | 391 | 0.00% | 11 / 85 ms |
| ripgrep | 2,558 | 0.00% | 2,558 | 0.00% | 69 / 286 ms |
| serde | 1,565 | 0.38% | 1,560 | 0.00% | 31 / 233 ms |
| helix | 3,696 | 3.46% | 3,568 | 0.00% | 64 / 312 ms |
| tokio | 2,540 | 2.09% | 2,676 | 0.00% | 32 / 277 ms |
| clap (not looked at) | 1,697 | 0.53% | 1,704 | 0.00% | 49 / 278 ms |
| flask | 665 | 0.00% | 665 | 0.00% | 10 / 56 ms |
| fastapi | 1,258 | 0.00% | 1,258 | 0.00% | 23 / 204 ms |
| pytest | 2,001 | 0.35% | 1,994 | 0.10% | 24 / 166 ms |
| django | 4,449 | 0.00% | 4,449 | 0.00% | 82 / 571 ms |
| sqlalchemy | 3,260 | 2.82% | 3,168 | 0.22% | 140 / 1,219 ms |
| langchain | 2,311 | 0.74% | 2,301 | 0.39% | 43 / 433 ms |
| scrapy (not looked at) | 1,544 | 0.84% | 1,543 | 0.78% | 11 / 159 ms |

- Without the four that were not looked at, Go misses 123 of 65,646 places (0.19%), Java 49 of 16,875 (0.29%), Rust 187 of 10,750 (1.74%) and Python 116 of 13,944 (0.83%). Wrong are none in Go and Rust, 13 in Java (0.08%) and 18 in Python (0.13%).
- The times are for 150 names of each repository. In home-assistant, 21,183 files, five of the commonest names (`hass`, `entity_id`, `native_value`, `_attr_name`, `is_on`) take 2.5 to 4.5 s each from the terminal. A question reads 3,000 files at most and says so when it leaves some out.
- The rules that follow types in Python were written with most of these Python repositories at hand, which is why so little is missed there. scrapy is the one to go by.
- Go: what is missed is a struct without a name that is reached through a named type (`type T struct{ inner struct{ name string } }`). 38 of the 46 in etcd are in files that are symbolic links, which are not indexed.
- Java: all 13 wrong are lines such as `public static final int LONG = DateFormat.LONG;`. Such a line declares a field and reads another of the same name, and galpi lists it for both. The truth has no declarations and the comparison knows a place by its line, so it counts the line as wrong. Of the 46 missed in netty, 20 are a name written alone in a class that has an ancestor outside the repository, which could declare the name. The other 25 are places of `ANY` and `is` in files that were not read: a question reads 3,000 files at most, and these words are in more.
- Rust: missed are values that come through a type of another crate (`editor.config().lsp`), structs made by a macro that calls itself, and parameters of closures without a written type. Fields without a name (`x.0`) and associated constants are not looked for. In tokio the analyzer decides nothing for 189 places, which are not counted.
- Python: the declaration is the one a type checker names, the first class in the order of ancestors that writes a type for the name, or else the first that gives it a value. In scrapy all 12 wrong are names in `__slots__` that the class also sets in a method: galpi names the line in `__slots__`, pyright the assignments, both in the same class. In langchain and sqlalchemy galpi names a subclass, or one class more, where a value may be of several. What is missed in sqlalchemy is nearly all in its tests: attributes of classes that a test function declares.
- In vscode (17,044 files) `name` takes 2.1 s, `dispose` 2.6 s and `lineNumber` 0.6 s, because every file with the name is read again. More than 3,000 files are not read for one question, and the answer says so.

## Uses that are not calls

Imports, types, values passed on, reads and ancestors, by file and line. The truth is again the compiler of the language.

| Language (repositories) | Found | Right |
| --- | ---: | ---: |
| TypeScript (4) | 98.04–99.97% | 93.17–100% |
| Python (4) | 99.27–99.82% | 99.74–100% |
| Go (3) | 99.60–100% | 100% |
| Java (5) | 97.74–100% | 99.53–100% |
| Rust (4) | 90.14–99.00% | 91.29–99.63% |

- The 93.17% are immich, where the compiler cannot resolve the workspace packages. The three other TypeScript repositories have at least 99.55%.

## Speed and size

Measured on 2026-12-23 with [perf.sh](perf.sh) on an Apple M4 with 24 GB of memory and macOS 15.6. Nothing else ran but the desktop of that machine and its screen sharing, together less than one core. The tools took turns and the order moved by one each round. Cells are medians: of five rounds for the first index, of three for netty in the first table and for tokio, rust-analyzer and vscode in the second.

- **First index** runs from the start of the command on a fresh copy to its end. **Peak memory** is that of all processes of the command. **Index size** is what lies on disk right after.
- **Callers of a symbol** asks a running server over MCP for the callers of three symbols, ten times each. The cell has the middle one and the slowest of the three. Since 0.3.3 such an answer also has a text search (`git grep`). On 2026-12-26 the middle one of the 46 [tasks for agents](#changing-a-definition-and-all-its-calls) took 15 ms in clap (645 files), 26 ms in ytm-rs (1,115), 30 ms in mybatis-3 (2,121), 29 ms in traefik (2,466), 41 ms in langchain (3,323), 64 ms in typeorm (3,829), 51 ms in techo5 (5,834) and 129 ms in openidea (11,688). With 0.3.2 it took 2 ms at most.
- **Edit to answer** runs from writing a new function into a file until a running server finds it. **Refresh by command** is the same without a server, with the command that brings the index up to date. Gortex has no such command.

### Speed against the other tools

| Repository (files) | Measured | galpi 0.3.0 | CodeGraph<br>1.6.7 | SpannerCG<br>0.1.19 | Gortex<br>v0.64.14 |
| --- | --- | ---: | ---: | ---: | ---: |
| flask (83) | First index (ms) | **201** | 812 | 567 | 798 |
|  | Peak memory (MB) | **22.8** | 348 | 420 | 506 |
|  | Index size (MB) | **1.3** | 5.8 | 5.1 | 34.1 |
|  | Callers of a symbol (ms) | 0.4 / 0.6 | **0.3 / 0.7** | 0.5 / 0.5 | 1.1 / 1.2 |
|  | Edit to answer (ms) | **74.1** | 471 | 377 | 204 |
|  | Refresh by command (ms) | **67.0** | 380 | 250 | - |
| ripgrep (105) | First index (ms) | **829** | 1,270 | 1,083 | 2,333 |
|  | Peak memory (MB) | **36.7** | 509 | 561 | 933 |
|  | Index size (MB) | **4.5** | 16.7 | 14.2 | 107 |
|  | Callers of a symbol (ms) | **0.5 / 0.6** | 0.9 / 129.6 | 1.0 / 1.6 | 3.2 / 17.4 |
|  | Edit to answer (ms) | **69.9** | 483 | 418 | 91.5 |
|  | Refresh by command (ms) | **94.5** | 386 | 274 | - |
| outline (2,560) | First index (ms) | **3,457** | 6,804 | 5,078 | 28,553 |
|  | Peak memory (MB) | **115** | 1,609 | 1,836 | 3,658 |
|  | Index size (MB) | **22.7** | 119 | 111 | 696 |
|  | Callers of a symbol (ms) | 0.9 / 1.2 | **0.8 / 1.4** | 2.6 / 3.6 | 10.2 / 16.9 |
|  | Edit to answer (ms) | **79.9** | 1,147 | 343 | 196 |
|  | Refresh by command (ms) | **168** | 2,056 | 500 | - |
| netty (3,686) | First index (ms) | **7,194** | 11,983 | 11,931 | 123,564 |
|  | Peak memory (MB) | **290** | 2,565 | 3,046 | 5,046 |
|  | Index size (MB) | **66.2** | 345 | 325 | 1,884 |
|  | Callers of a symbol (ms) | 1.2 / 1.3 | **0.4 / 1.5** | 7.9 / 10.2 | 7.3 / 16.3 |
|  | Edit to answer (ms) | **113** | 1,839 | 823 | 224 |
|  | Refresh by command (ms) | **200** | 3,013 | 1,136 | - |
| tokio (816) | First index (ms) | **2,631** | 2,661 | 2,646 | not run |
|  | Peak memory (MB) | **63.1** | 804 | 958 | not run |
|  | Index size (MB) | **13.9** | 48.5 | 45.1 | not run |
|  | Callers of a symbol (ms) | **0.7 / 0.7** | 1.8 / 3.3 | 1.0 / 2.3 | not run |
|  | Edit to answer (ms) | **92.8** | 569 | 449 | not run |
|  | Refresh by command (ms) | **121** | 520 | 339 | not run |
| rust-analyzer (1,554) | First index (ms) | **6,753** | 8,506 | 6,923 | not run |
|  | Peak memory (MB) | **156** | 1,894 | 2,026 | not run |
|  | Index size (MB) | **47.8** | 154 | 137 | not run |
|  | Callers of a symbol (ms) | **0.9 / 1.4** | 1.8 / 64.7 | 2.5 / 2.6 | not run |
|  | Edit to answer (ms) | **132** | 381 | 353 | not run |
|  | Refresh by command (ms) | **181** | 1,160 | 607 | not run |

- galpi has the lowest number in 33 of the 36 rows. In four of them its rounds overlap those of another tool, so take them as level: the first index of tokio (CodeGraph and SpannerCG), rust-analyzer (SpannerCG) and flask (SpannerCG, through one slow round of galpi), and edit to answer in ripgrep (Gortex).
- The other three rows are callers of a symbol. CodeGraph's middle query is faster in flask, outline and netty, by up to 0.9 ms. SpannerCG's slowest is faster in flask (0.5 against 0.6 ms). Over all repositories measured, the slowest query takes galpi 1.4 ms, SpannerCG 10.2, Gortex 17.4 and CodeGraph 129.6.
- Gortex found no callers of one symbol in flask, and SpannerCG none of one in ripgrep. Those cells cover the other two symbols. Gortex was not run on tokio and rust-analyzer, to keep the measurement short.
- One more first index of each repository of the accuracy tables, in turns and without Gortex: galpi is the fastest in 27 of 29 (nest counts with and without its packages linked). It takes 1.07 times as long as the fastest in tokio and 1.06 times in rust-analyzer. Over all of them CodeGraph takes 1.78 and SpannerCG 1.61 times as long as galpi (medians).
- 0.4.0 was compared with 0.3.3 on 2026-12-29 with [gate.sh](gate.sh) in outline, django, prometheus, junit, netty and ripgrep, three rounds in turns.
    - The first index takes 0.41 to 0.63 times as long. Its peak memory falls in four of them (291 to 182 MB in netty) and rises in prometheus (90 to 122 MB) and ripgrep (37 to 77 MB). The index has the same size.
    - After an edit in prometheus a new function shows after 133 ms instead of 99 with a server running, and after 116 instead of 98 by the command. In the other five these times change by -15 to +11%.
    - Of the 18 symbols asked, three answers take longer: `SSL_getTask` (22.5 ms instead of 12.4) and `formatErrorMessage` (16.3 instead of 13.0) in netty, where tests are now looked for through what overrides a method too, and `errToString` in outline (2.0 instead of 1.1). The other 15 are within 1.3 ms.
    - A name that is no symbol is looked for as a field in every file. Asked of a running server, a name that is nowhere takes 0.40 s instead of 0.18 in home-assistant (21,183 files), 34 ms instead of 19 in netty, 31 instead of 19 in django and 14 instead of 10 in prometheus.
    - The gate of this repository ([gate.sh](gate.sh)) counts the memory, the edit in prometheus and the two netty answers as failures. They come with reading on several threads, with following overrides and with looking for fields, and are not bugs.
- 0.3.2 was compared with 0.3.1 on 2026-12-25. The index of 14 repositories in all five languages has the same size and the same links. Of 200 symbols in each of nine repositories the middle answer takes as long as before (0.2 to 0.5 ms, 2.3 ms in immich). The slowest twentieth goes from 0.6 to 11 ms in nest and from 1.1 to 2.2 ms in outline, because a member that nothing calls is looked for as a property. The mean answer has 6 (flask) to 40% (vue-core) more characters, for the code around the calls.
- 0.3.1 was compared with 0.3.0 in outline, immich, gin, flask, gson and fd on 2026-12-24. The first index and both times after an edit are level. The index is 1 to 4% larger, and indexing takes at most 2 MB more memory. Answers about TypeScript and JavaScript take longer, because they also look for wrappers and for files that are not read: callers of a symbol take 1.1 / 1.4 ms instead of 0.8 / 1.1 in outline, and 2.6 ms more in immich, which has 415 `.svelte` files. It shows most for a name used in thousands of files: `URI` in vscode takes 58 ms instead of 25.
- A new session gets its first right answer after 8 to 10 ms from galpi, 425 to 703 ms from CodeGraph and 263 to 427 ms from SpannerCG (outline, netty and rust-analyzer, index present).

### Speed against 0.2.1

| Repository (files) | First index (ms) | Peak memory (MB) | Index size (MB) | Callers of a symbol (ms) | Edit to answer (ms) | Refresh by command (ms) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| outline (2,560) | 2,738 → 3,470 (+27%) | 63.3 → 114 | 18.1 → 22.7 | 0.2 / 0.5 → 0.8 / 1.1 | 71.8 → 78.0 | 278 → 177 |
| django (3,054) | 5,292 → 5,922 (+12%) | 94.5 → 125 | 40.5 → 51.0 | 0.2 / 1.3 → 0.4 / 2.2 | 90.8 → 88.4 | 246 → 425 |
| prometheus (1,056) | 3,607 → 3,792 (+5%) | 117 → 88.1 | 24.2 → 27.6 | 0.5 / 1.6 → 0.2 / 0.6 | 96.6 → 103 | 139 → 97.4 |
| junit (1,822) | 2,506 → 2,706 (+8%) | 111 → 166 | 20.8 → 25.7 | 0.2 / 1.1 → 0.4 / 2.0 | 76.1 → 95.2 | 110 → 176 |
| netty (3,686) | 6,721 → 7,336 (+9%) | 237 → 286 | 53.7 → 66.2 | 0.6 / 1.7 → 1.2 / 1.3 | 84.0 → 143 | 166 → 206 |
| ripgrep (105) | 638 → 834 (+31%) | 29.5 → 36.1 | 3.3 → 4.5 | 0.1 / 0.5 → 0.5 / 0.6 | 91.6 → 70.5 | 86.3 → 99.0 |
| tokio (816) | 2,142 → 2,631 (+23%) | 36.7 → 63.2 | 10.4 → 13.9 | 0.1 / 0.3 → 0.7 / 0.7 | 186 → 73.6 | 184 → 118 |
| rust-analyzer (1,554) | 9,794 → 6,635 (-32%) | 103 → 155 | 33.0 → 47.8 | 0.5 / 0.7 → 0.9 / 1.4 | 3,064 → 142 | 3,050 → 179 |
| vscode (17,044) | 62,433 → 85,343 (+37%) | 364 → 446 | 422 → 496 | 0.4 / 20.1 → 1.5 / 25.2 | 111 → 136 | 1,320 → 1,253 |

0.3.0 reads the types and values of every file and follows them, which costs time and space:

- The first index takes 5 to 37% longer, except in rust-analyzer, where it takes 32% less.
- The index grows by 14 to 45%. Memory rises by up to 82 MB, and falls in prometheus.
- A running server shows an edit after 71 to 143 ms. 0.2.1 needed 3.1 s in rust-analyzer when a new function was added.
- Most queries take under 1 ms longer. The slowest measured, 5,558 callers of `toDisposable` in vscode, takes 25 ms, before 20.
- After a class gets a new member, 0.3.0 does more work than 0.2.1 in TypeScript and Python (next section).

### After a class gets a new member

[class-edit.py](class-edit.py) adds a member to a type that many files use and watches the processes of each tool until they rest. Each edit was made once, so take small differences as level.

| New member in | Files that wait in galpi | galpi 0.3.0 | CodeGraph<br>1.6.7 | SpannerCG<br>0.1.19 | An answer of galpi meanwhile / at rest |
| --- | ---: | ---: | ---: | ---: | ---: |
| `Model` of outline (TypeScript) | 1,453 | **0.6 s** | 2.7 s | 0.8 s | 16 / 0.5 ms |
| `DisposableStore` of vscode (TypeScript, 17,044 files) | 9,743 | 18.4 s | 45.9 s | **10.9 s** | 376 / 21 ms |
| `StateMachine` of home-assistant (Python, 21,183 files) | 1 | **1.9 s** | 34.3 s | 7.4 s | 260 / 3 ms |
| `Matcher` of prometheus (Go) | 0 | **0.1 s** | 2.0 s | 0.7 s | 1 / 1 ms |
| `ByteBuf` of netty (Java) | 0 | **0.1 s** | 3.8 s | 1.8 s | 2 / 1 ms |
| `Module` of rust-analyzer (Rust) | 0 | **0.3 s** | 2.7 s | 1.7 s | 1 / 1 ms |

- SpannerCG rests first in vscode, galpi in the other five. The new member itself is in galpi's index after 0.1 to 0.3 s, in SpannerCG's after 0.4 to 2.3 s and in CodeGraph's after 0.4 to 3.7 s. What the other two do after that was not looked into.
- In TypeScript galpi judges the calls of every file that leans on the class again, on one core. In Python it looks for the files the member matters to, which takes long in a very large repository.
- galpi judges a call that still waits when somebody asks, so its answers are right meanwhile but slower. The slowest took 0.4 s. The slowest of SpannerCG took 7.5 s and of CodeGraph 12.0 s.
- With 0.2.1 no file waits after these edits: for a new member it looks only for files that name it, as 0.3.0 still does in Go, Java and Rust. With 0.3.0 none waits after an edit inside a function body either (tried in vscode and home-assistant).
- The first index of the two large repositories, once each: vscode 77 s with galpi, 117 s with SpannerCG and 195 s with CodeGraph. home-assistant 42, 64 and 98 s.

## Token efficiency and agent evaluation

Measured on 2026-12-23 with [tokens.sh](tokens.sh) across 100 stratified symbols (25 each from `outline`, `py-sqlalchemy`, `go-prometheus`, and `java-junit`, split evenly across focused symbols, long definitions of 60 or more lines, homonyms in five or more files, hubs with 40 or more confirmed callers, and symbols with unconfirmed calls). Token counts come from a deterministic code-aware estimator, not from a model's tokenizer. The script records exact UTF-8 byte counts alongside them.

### Fixed per-turn MCP schema tax

Every turn in an MCP session pays the server's `initialize.instructions` and `tools/list` schema in the prompt context before any tool is called.

| Tool | MCP tools | `instructions` (B / tok) | `tools/list` (B / tok) | Per turn (B / tok) | 20 turns (tok) | Against galpi |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| galpi 0.3.0 | 1 | 625 / 242 | 2,442 / 955 | 3,067 / 1,197 | 23,940 | 1.00x |
| CodeGraph 1.6.7 | 1 | 1,157 / 478 | 1,962 / 746 | 3,119 / 1,224 | 24,480 | 1.02x |
| Gortex v0.64.14 | 21 | 398 / 149 | 14,783 / 4,714 | 15,181 / 4,863 | 97,260 | 4.06x |

- 0.3.0 answers more questions with the same single tool. It costs 3,067 bytes (1,197 tokens) per turn, up from 2,100 bytes (797 tokens) in 0.2.1, and is now about as large as CodeGraph's. With the 21 tools Gortex shows by default it is four times that.
- 0.3.2 costs 3,538 bytes (1,390 tokens) per turn, for the questions it adds and the command to use in a shell. 0.3.3 says the same in 2,769 bytes (1,088 tokens). The instructions its installer offers to write take about 385 more in each session.

### Stratified 100-symbol response efficiency

Compares `find_symbol` default and compact (`source: false, snippets: false`) modes against a deterministic `rg` (capped at 200 matching lines) + 80-line definition `Read` baseline and `CodeGraph` (`codegraph_explore` / `codegraph_callers`). A name with more than four defining files includes both the disambiguation turn and the narrowed lookup.

| Kind of symbol (number) | galpi, default | galpi, compact | `rg` + Read | `rg` + Read / galpi | CodeGraph explore | CodeGraph callers |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| focused (20) | 741 | 350 | 1,797 | 2.42x | 1,078 | 310 |
| long definition (20) | 1,150 | 582 | 9,230 | 8.03x | 4,957 | 1,857 |
| homonym (20) | 1,604 | 1,110 | 7,329 | 4.57x | 9,669 | 454 |
| hub (20) | 1,403 | 870 | 7,136 | 5.09x | 2,453 | 2,125 |
| with unconfirmed calls (20) | 1,186 | 799 | 8,288 | 6.99x | 2,520 | 190 |
| **All** (100) | 1,153 | 715 | 6,979 | 6.06x | 3,040 | 543 |

The cells are medians in tokens. Over all 100 symbols galpi's answers add up to 124,198 tokens by default and 75,201 compact, against 438,984 for `codegraph_explore`, 113,260 for `codegraph_callers` (callers only, without source), 893,684 for `rg` + Read capped at 200 lines and 2,508,257 for it uncapped. The symbols are picked from galpi's own index, so they are not the same 100 as in 0.1.2. SpannerCG is not in this measurement.

For the symbols with the most callers the default answer is often larger than `codegraph_explore`'s: for 25 of 40 in six repositories, though smaller in total (128,524 against 162,874 bytes). With `snippets: false` it is larger for 3 of them. Of 120 symbols picked at random it is smaller for 100.

### Changing a definition and all its calls

Measured on 2026-12-26 with paid models, after the design and the bar had been written down: a parameter is added to one function or method, and every call of it has to pass a value. Claude Code 2.1.358 had a shell in a sandbox and its editing tools. Galpi 0.3.3 and CodeGraph 1.6.7 were set up the way their installers do it, instructions included. 46 tasks in eight public repositories, 643 sessions. The compiler's own list of calls graded the edits.

| Model | Tools | Sessions | Cost per session | Time | Calls missed |
| --- | --- | ---: | ---: | ---: | ---: |
| Opus 5.6 | Claude Code alone | 92 | $0.177 | 16 s | 0 of 1,462 |
|  | with galpi | 91 | **$0.141** | **12 s** | 0 of 1,450 |
|  | with CodeGraph | 46 | $0.211 | 16 s | 0 of 731 |
| Haiku 5.5 | Claude Code alone | 138 | $0.0074 | 22 s | 0 of 2,193 |
|  | with galpi | 138 | **$0.0064** | **19 s** | 0 of 2,193 |
|  | with CodeGraph | 138 | $0.0084 | 22 s | 0 of 2,193 |

- The bar was 20% less cost or time than Claude Code alone, with a 95% range (tasks drawn again) that stays clear of 0. **Opus meets it**: cost -21% (-27 to -13), time -23% (-28 to -18). With the state of the prompt cache evened out, the cost is -19% (-26 to -11). **Haiku does not**: cost -14% (-21 to -8), time -15% (-21 to -7).
- Galpi does not make the result more correct. No session missed a call. The grader marked one task wrong in all 14 of its sessions, for a call through a dynamic `import()` that the compiler does not follow. Read by hand, those edits are right.
- It helps most where other definitions have the same name (21 tasks): cost -27% with Opus and -19% with Haiku. Where the name is all but unique (25 tasks) it is -14% and -8%, as `grep` and `sed` do well there. This split was not part of the bar.
- The agents called CodeGraph's tool in 9 of 184 sessions, so its rows show what it costs to have it there in this kind of work, not what its answers are worth. Galpi was called in all 229.
- Every call gets the same value here. Edits that differ from call to call, and work on features, were not measured. The answers of 0.3.3 were tuned on eight other tasks in the same repositories. The edited code was not compiled. After the sessions, a review led to corrections in the text search at the end of an answer. For these tasks they change its heading, and in six of the 46 answers up to three listed lines. The answers got 0.9% longer. Nothing here shows a saving for everyday work such as building, planning or reviewing a change.

<details>
<summary>The 46 tasks (definition; its calls of all calls with that name)</summary>

They were drawn by rule: 8 to 40 calls in at least four files, all calls of that name resolved by the compiler, and no other declaration that would have to change with it.

| Repository | Definitions |
| --- | --- |
| typeorm/typeorm (a68efba) | `build` (packages/typeorm/src/metadata/IndexMetadata.ts:193; 8 of 105), `removeIndex` (packages/typeorm/src/schema-builder/table/Table.ts:332; 10 of 11), `broadcastAfterQueryEvent` (packages/typeorm/src/subscriber/Broadcaster.ts:499; 24 of 24), `BeforeUpdate` (packages/typeorm/src/decorator/listeners/BeforeUpdate.ts:8; 8 of 8) |
| mybatis/mybatis-3 (b5f9844) | `getSetterType` (src/main/java/org/apache/ibatis/reflection/MetaClass.java:69; 16 of 55), `setLogWriter` (src/main/java/org/apache/ibatis/jdbc/ScriptRunner.java:98; 18 of 21), `getOriginalObject` (src/main/java/org/apache/ibatis/reflection/MetaObject.java:83; 8 of 8), `unwrapThrowable` (src/main/java/org/apache/ibatis/reflection/ExceptionUtil.java:30; 19 of 19) |
| traefik/traefik (65afa7e) | `AddRoute` (pkg/muxer/tcp/mux.go:122; 20 of 47), `withStatus` (pkg/api/criterion.go:54; 9 of 9), `New` (pkg/server/service/loadbalancer/mirror/mirror.go:44; 18 of 734), `SetDefaults` (pkg/config/static/entrypoints.go:215; 19 of 119), `NewProxyBuilder` (pkg/proxy/httputil/builder.go:29; 12 of 28), `Read` (pkg/types/file_or_content.go:20; 33 of 128), `WriteStickyCookie` (pkg/server/service/loadbalancer/sticky.go:131; 12 of 12), `NewBackOff` (pkg/job/job.go:25; 14 of 14) |
| clap-rs/clap (275db34) | `is_hide_set` (clap_builder/src/builder/possible_value.rs:177; 12 of 35), `is_positional` (clap_builder/src/builder/arg.rs:4431; 25 of 27), `get_matches_from` (clap_builder/src/builder/command.rs:758; 13 of 13), `contains_id` (clap_builder/src/parser/matches/arg_matches.rs:523; 8 of 8) |
| langchain-ai/langchain (8026ff0) | `hook_config` (libs/langchain_v1/langchain/agents/middleware/types.py:881; 25 of 25), `convert_to_json_schema` (libs/core/langchain_core/utils/function_calling.py:577; 13 of 13), `get_template_variables` (libs/core/langchain_core/prompts/string.py:298; 11 of 11), `get_pydantic_field_names` (libs/core/langchain_core/utils/utils.py:193; 15 of 15) |
| l0ng-ai/openidea (d7ce632) | `loadJson` (src/features/templates/storage.ts:3; 9 of 27), `onFileOperation` (src/platform/fileOps.ts:27; 10 of 10), `targetOf` (src/features/database/model.ts:427; 12 of 36), `attachDocument` (src/editor/core/model/attachment.ts:49; 30 of 69), `joinPath` (src/features/project-tree/paths.ts:6; 24 of 112), `formatBytes` (src/features/debugger/memory/rows.ts:66; 24 of 55), `refreshMemory` (src/features/debugger/memory/memoryState.ts:47; 15 of 15), `registerEndpointProvider` (src/workbench/contributions/services.ts:474; 20 of 21) |
| HuskerMinion/techo5 (66cc4f2) | `Valid` (echod/internal/update/manifest.go:306; 16 of 37), `ValidName` (echod/pkg/addonapi/manifest.go:24; 23 of 33), `Sounding` (echod/internal/hardware/speaker/speaker.go:1966; 12 of 44), `ReadFrame` (echod/pkg/addonapi/wire.go:326; 18 of 53), `Weekday` (echod/internal/lib/locale/locale.go:381; 10 of 29), `Parse` (echod/internal/lib/skinpack/skinpack.go:176; 27 of 314), `openDashboard` (echod/internal/feature/display/dashboard.go:51; 10 of 10), `WriteEnd` (echod/internal/feature/vendorwake/extractproto/stream.go:180; 8 of 8) |
| grapedjuice/ytm-rs (562ed8d) | `is` (src/ui/widgets.rs:2125; 12 of 228), `is_host` (src/ui/jam.rs:103; 15 of 15), `set_volume` (src/audio.rs:813; 16 of 40), `choose` (src/ui/lyric_prefs.rs:157; 15 of 39), `base_color` (src/ui/shell.rs:256; 15 of 15), `move_track` (src/ui/queue.rs:832; 20 of 20) |

</details>

### Adding a parameter to a method that several types implement

Measured on 2026-12-28 with paid models, after the design, the bar and the tasks had been written down: a required parameter is added to a method, to everything that implements or overrides it, and every call has to pass a value. Claude Code 2.1.358 had a shell in a sandbox and its editing tools. Galpi 0.4.0 (before its last two fixes, see below), CodeGraph 1.6.7, Gortex 0.64.14, Graphify 0.9.133 and Serena 2.1.0 were set up the way their installers do it, instructions included, with their indexes made beforehand. 40 tasks, eight per language, in 20 public repositories that galpi had not been built or tried on. 1,040 sessions, none left out. The compilers' own lists of declarations and calls graded the edits.

| Model | Tools | Sessions | Everything right | Calls missed | Cost per session | Time | Sessions that used the tool |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Opus 5.6 | Claude Code alone | 80 | 97.5% | 2 of 838 | $0.210 | 19 s | |
|  | with galpi | 80 | 97.5% | 2 of 838 | **$0.135** | **9 s** | 80 |
|  | with CodeGraph | 40 | 97.5% | 1 of 419 | $0.283 | 20 s | 16 |
|  | with Gortex | 40 | 97.5% | 1 of 419 | $0.538 | 44 s | 40 |
|  | with Graphify | 40 | 97.5% | 1 of 419 | $0.233 | 64 s | 40 |
|  | with Serena | 40 | 95.0% | 3 of 419 | $0.226 | 20 s | 20 |
| Haiku 5.5 | Claude Code alone | 120 | 85.0% | 48 of 1,257 | $0.0103 | 33 s | |
|  | with galpi | 120 | **97.5%** | 3 of 1,257 | **$0.0044** | **10 s** | 120 |
|  | with CodeGraph | 120 | 84.2% | 15 of 1,257 | $0.0109 | 31 s | 8 |
|  | with Gortex | 120 | 82.5% | 83 of 1,257 | $0.0289 | 57 s | 118 |
|  | with Graphify | 120 | 84.2% | 47 of 1,257 | $0.0116 | 80 s | 120 |
|  | with Serena | 120 | 90.8% | 11 of 1,257 | $0.0101 | 34 s | 5 |

What galpi takes off, with the 95% range (tasks drawn again). The last two columns have the three tasks that a later fix changes measured again.

| Against | Model | Cost | Time | Cost, after the fix | Time, after the fix |
| --- | --- | ---: | ---: | ---: | ---: |
| Claude Code alone | Opus 5.6 | -36% (-41 to -30) | -52% (-58 to -47) | -34% | -51% |
|  | Haiku 5.5 | -57% (-62 to -52) | -69% (-75 to -63) | -54% | -66% |
| CodeGraph | Opus 5.6 | -52% (-56 to -48) | -54% (-60 to -47) | -51% | -53% |
|  | Haiku 5.5 | -59% (-64 to -54) | -67% (-74 to -60) | -57% | -64% |
| Gortex | Opus 5.6 | -75% (-77 to -72) | -79% (-83 to -76) | -74% | -79% |
|  | Haiku 5.5 | -85% (-87 to -82) | -82% (-86 to -78) | -84% | -80% |
| Graphify | Opus 5.6 | -42% (-47 to -37) | -86% (-90 to -81) | -40% | -85% |
|  | Haiku 5.5 | -62% (-66 to -58) | -87% (-90 to -84) | -60% | -86% |
| Serena | Opus 5.6 | -40% (-45 to -34) | -54% (-60 to -47) | -38% | -53% |
|  | Haiku 5.5 | -56% (-61 to -51) | -70% (-76 to -63) | -54% | -66% |

- The bar was 20% less cost or time with a range that stays clear of 0, the other of the two no more than 10% higher, and no more than 5 points fewer sessions with everything right. All ten pairs meet it.
- **This was the third attempt.** Twice before, with 29 and 32 other tasks of this kind and only `find_symbol`, the bar was missed. Against Claude Code alone, cost and time were -19% and -16% with Opus and -14% and -18% with Haiku, then -14% and -30% with Opus (which meets it) and -16% and -19.2% with Haiku. `change_signature` was built after that.
- **It is the very work `change_signature` does.** Renaming, removing a parameter and questions about code were not measured here. In everyday sessions tried earlier no saving was seen.
- With Opus the result is as correct with galpi as without it. What it saves is cost and time. With Haiku it is also more often right.
- CodeGraph and Serena were seldom called, so their rows show mostly what it costs to have them there in this kind of work, not what their answers are worth. Serena's language server found 4 of the 35 calls of one task in containerd. Making the indexes is not in the times.
- The grader takes one right edit in diesel for a missed call, in nearly all sessions with that task. It was left as it is. Otherwise galpi's 200 sessions are all right.
- Two defects were found by reading the results. Galpi called a change complete although object literals that implement the interface were left as they were. It lists them now, and agents look at them, which costs more in three of the 40 tasks: 15 sessions, all right, are in the last two columns. And it wrote `audit` where a session had left out the quotes of `"audit"`. It refuses that now, which changes none of the 40 answers.
- Galpi writes the parameter as it is told, also where a body does not use it. Compilers and linters may warn there. The edited code was not compiled.

**In several worktrees at once.** 33 of these tasks, from the 13 repositories with more than one: a new worktree for each task, all made at the same moment without an index, with one session in each. The time includes what a tool needs to get ready.

| Model | Tools | Sessions | Everything right | Cost per session | Time |
| --- | --- | ---: | ---: | ---: | ---: |
| Opus 5.6 | Claude Code alone | 66 | 97.0% | $0.216 | 19 s |
|  | with galpi | 66 | 97.0% | **$0.138** | **10 s** |
| Haiku 5.5 | Claude Code alone | 99 | 91.9% | $0.0102 | 33 s |
|  | with galpi | 99 | 96.0% | **$0.0049** | **12 s** |
|  | with Serena | 99 | 89.9% | $0.0100 | 33 s |

- Against Claude Code alone: cost -36% (-42 to -30) and time -50% (-57 to -42) with Opus, -52% (-57 to -47) and -63% (-69 to -57) with Haiku. Against Serena with Haiku: -52% (-56 to -47) and -64% (-69 to -58).
- These three pairs had missed the bar with an earlier build, on other tasks. Of CodeGraph, Gortex and Graphify there is only that earlier measurement, with Haiku: galpi took 53, 70 and 87% less time and 26, 77 and 24% less cost.
- 264 sessions were planned and 429 ran, as the number of repetitions had been left out of the command. Both counts were judged and both meet the bar.

<details>
<summary>The 40 tasks (method; its declarations, its calls, and whether the parameter goes last)</summary>

They were drawn by rule: 3 to 15 declarations and 5 to 40 calls in at least four files. Left out before any session: declarations written by a macro, and types with overloads of that name, as the compilers' lists are not reliable there.

| Repository | Methods |
| --- | --- |
| BabylonJS/Babylon.js (0bb9879) | `maximizeInPlaceFromFloats` (packages/dev/core/src/Maths/tensor.ts:245; 8, 13), `isTrue` (packages/dev/core/src/Engines/Processors/Expressions/shaderDefineExpression.ts:28; 6, 6) |
| backstage/backstage (cfde185) | `getIndexer` (plugins/search-backend-node/src/types.ts:107; 5, 10), `readConfigData` (packages/config-loader/src/sources/types.ts:77; 8, 13), `getPrivateSigningKey` (packages/backend-defaults/src/entrypoints/auth/plugin/keys/types.ts:34; 3, 9, last) |
| mikro-orm/mikro-orm (0b8bba1) | `propertyToColumnName` (packages/core/src/naming-strategy/NamingStrategy.ts:23; 5, 11), `nativeDelete` (packages/core/src/drivers/IDatabaseDriver.ts:129; 4, 12) |
| microsoft/playwright (854ed01) | `updateExtraHTTPHeaders` (packages/playwright-core/src/server/page.ts:74; 6, 7) |
| celery/celery (a81ddb8) | `_get_info` (celery/concurrency/base.py:164; 5, 6) |
| matplotlib/matplotlib (9a6b983) | `set_message` (lib/matplotlib/backend_bases.py:3087; 6, 5, last) |
| python/mypy (9f6f068) | `visit_comparison_expr` (mypy/visitor.py:75; 15, 5), `record_incomplete_ref` (mypy/semanal_shared.py:113; 3, 8, last) |
| sympy/sympy (562ebf5) | `emptyPrinter` (sympy/printing/printer.py:351; 10, 11), `exsqrt` (sympy/polys/domains/domain.py:1539; 6, 29) |
| Textualize/textual (f69e7d7) | `get_optimal_width` (src/textual/visual.py:147; 5, 5, last), `merge` (src/textual/css/styles.py:739; 3, 8, last) |
| containerd/containerd (fe1c32d) | `Pull` (internal/cri/server/images/service.go:50; 3, 35), `Subscribe` (core/events/events.go:79; 6, 15), `UpdateImage` (internal/cri/server/service.go:105; 3, 5, last), `Transfer` (core/transfer/transfer.go:32; 5, 16) |
| minio/minio (7aac2a2) | `ReadFile` (cmd/storage-interface.go:93; 6, 9) |
| hashicorp/terraform (ff79b3b) | `ProvisionOutput` (internal/terraform/hook.go:102; 8, 6), `IsLocalOperations` (internal/command/meta_backend.go:93; 4, 5, last), `LogFindingLatestVersion` (internal/command/views/provider_installation_logger.go:32; 5, 5) |
| apache/calcite (6ffa084) | `getStructKind` (core/src/main/java/org/apache/calcite/rel/type/RelDataType.java:90; 4, 24, last), `allowLenientCoercion` (core/src/main/java/org/apache/calcite/sql/validate/SqlConformance.java:722; 4, 6), `expandOrderExpr` (core/src/main/java/org/apache/calcite/sql/validate/SqlValidator.java:755; 3, 5, last) |
| google/guava (8828ed0) | `addOutEdge` (android/guava/src/com/google/common/graph/NetworkConnections.java:76; 5, 5) |
| jhy/jsoup (d90d575) | `wantsNodes` (src/main/java/org/jsoup/select/Evaluator.java:129; 5, 9) |
| apache/lucene (022ac71) | `toComponent2D` (lucene/core/src/java/org/apache/lucene/geo/Geometry.java:22; 11, 5), `getNumIndexDimensions` (lucene/core/src/java/org/apache/lucene/index/PointValues.java:490; 12, 17, last) |
| apache/zookeeper (2af5728) | `waitForNewLeaderAck` (zookeeper-server/src/main/java/org/apache/zookeeper/server/quorum/LearnerMaster.java:145; 3, 5, last) |
| diesel-rs/diesel (7418251) | `applied_migrations` (diesel_migrations/src/migration_harness.rs:162; 4, 9), `finish` (diesel/src/query_builder/mod.rs:202; 4, 17) |
| nushell/nushell (0fe8a76) | `collect_data` (crates/nu-explore/src/explore/views/mod.rs:105; 7, 9), `flush` (crates/nu-plugin-core/src/interface/mod.rs:69; 8, 5), `custom_value_partial_cmp` (crates/nu_plugin_polars/src/dataframe/values/mod.rs:346; 3, 8) |
| wezterm/wezterm (5bd1a6a) | `set_position` (wezterm-gui/src/quad.rs:107; 4, 14), `image_dimensions` (window/src/bitmaps/mod.rs:98; 3, 20, last), `get_current_working_dir` (mux/src/pane.rs:330; 8, 7, last) |

</details>

### External LLM unprompted MCP evaluation and subagent A/B

These three evaluations call paid models. They were made with galpi 0.1.1 and 0.1.2 and **not repeated with 0.3.0**. The samples are small, so they show what happened in these sessions and are no general claim on cost or success.

- **Unprompted external MCP evaluation (`codex-cli 0.179.0`, 2026-12-21)**: 12 developer prompts on `outline` (8 symbol/caller/impact/outline prompts and 4 negative env-var/string/JSON/YAML prompts) plus 1 unsupported-language Rust lookup, with **zero mention** of Galpi or `find_symbol` in any prompt (`--ignore-user-config --ephemeral --sandbox read-only`):
  - **Control (no MCP)** vs **`v0.1.1` baseline MCP** vs **tuned MCP** (routing-aware `instructions`/description, `source: false` hint, unsupported-language notice, and per-file caller packing):
    - Unprompted `find_symbol` call rate on positive prompts: `0/8` (control) -> `3/8` (`v0.1.1`) -> **`8/8` (100%, tuned)**, and first-tool call rate `0/8` -> **`8/8` (100%)**.
    - Negative prompt over-calling: **`0/4`** across all arms, and the unsupported-language Rust lookup dropped from 3 wasted `find_symbol` retries (73,322 input tokens, 13 s) to **0 calls** (28,338 input tokens, 6 s).
    - On the 8 positive prompts, tuned MCP cut shell calls by **56.5%** (23 -> 10), tool output bytes by **61.9%** (112,944 -> 42,983 B), uncached input tokens by **56.2%** (101,889 -> 44,636), and output tokens by **15.5%** (4,022 -> 3,398) relative to control, while all 12 prompts answered accurately in every arm.
- **4-language subagent A/B (2026-12-21)**: 16 tasks (4 per language across `outline`, `py-sqlalchemy`, `go-prometheus`, and `java-junit`: focused impact, homonym refactoring, multi-hop/method tracing, and a negative literal-string search) run with and without `galpi` (32 task evaluations). Both arms reached 16/16 accuracy with **0/4** negative over-calls; the `galpi` arm reduced tool output bytes by **51.1%** (737,414 -> 360,871 B), total input tokens by **20.7%** (354,565 -> 281,044), output tokens by **26.7%** (84,384 -> 61,854), tool calls by **24.5%** (155 -> 117), and wall-clock time by **28.2%** (682 s -> 490 s).
- **Earlier Claude Code pilot (2026-12-14)**: Claude Code 2.1.346 with `claude-sonnet-5-5` on two SWE-bench Verified tasks called the graph tool in 0 of 16 sessions without prompt guidance and 24 of 24 with a guidance sentence. Re-measuring unprompted pass rates and end-to-end costs on a larger SWE-bench sample remains future work.

## Reproduce the measurements

Run from the Galpi repository root. [fetch-corpus.sh](fetch-corpus.sh) downloads the pinned source archives. The corpus is input for static analysis.

- [quality.sh](quality.sh) compares import resolution. Its header lists the language flags and compiler dependencies.
- [calls.sh](calls.sh) builds the tool and compares call links with the compiler or language server. Its header covers `PYTHON=1`, `GO=1`, `JAVA=1`, `RUST=1` and `TRUTH=keep`.
- [others.sh](others.sh) compares links from the other tools against the same oracle. Run `calls.sh` for the same language first.
- [properties-truth.mjs](properties-truth.mjs) and [properties-compare.mjs](properties-compare.mjs) compare fields and properties with the TypeScript compiler. Their headers have the usage. For the other languages the truth tools write the places of fields ([truth-go.sh](truth-go.sh), [truth-java.sh](truth-java.sh) and [truth-rust.sh](truth-rust.sh) as `<prefix>.fields.jsonl`, [calls-truth.py](calls-truth.py) when called with `fields`), and `properties-compare.mjs` reads them.
- [perf.sh](perf.sh) measures indexing, query latency, size, and edit reflection on macOS and Linux. It writes Markdown and JSON results.
- [class-edit.py](class-edit.py) adds a member to a much-used class and measures how long each tool works afterwards and how fast it answers meanwhile. Its header has the usage.
- [gate.sh](gate.sh) runs an interleaved A/B performance and row-level index-parity (`same-index.py`) regression gate comparing a candidate binary (`GALPI`) against a baseline (`GALPI_BASE`). It powers `.github/workflows/perf-gate.yml`.
- [worktree.sh](worktree.sh) measures git worktree index seeding, copy-on-write private blocks (macOS APFS) vs full allocated blocks (Linux non-CoW), live server startup, and graph parity (`galpi calls` and `galpi edges`) across TypeScript, Python, Go, and Java repositories.
- [bulk-git.sh](bulk-git.sh) measures CLI and live MCP recovery under 50/200/500-file mixed `git checkout` branch switches (modify, delete, add, rename) and 2,000-file ignored-folder event floods (`.git`, `node_modules`, `target`), checking graph parity after each switch.
- [stress.sh](stress.sh) runs an 8-server concurrent cold-init race and an 8-client read/write storm with cursor pagination, continuous file edits, and periodic CLI `galpi index` runs, tracking SQLite lock errors, latency percentiles, WAL size, RSS drift, open FDs, and final graph parity.
- [tokens.sh](tokens.sh) measures fixed per-turn MCP schema tax (`initialize.instructions` + `tools/list`), stratified 5-category symbol response tokens and internal token breakdown across repositories, hub cursor pagination overhead, and comparisons against `rg + Read` and optional peer MCP servers.
- [install.sh](install.sh) runs the one-line install in an empty home folder, with the configs of all 33 agents in it.

For a TypeScript call-link run on Outline, prepare the corpus and pinned compiler first.

```sh
sh measure/fetch-corpus.sh
npm ci --prefix measure/truth-ts --ignore-scripts
ONLY=outline sh measure/calls.sh
```

For a side-by-side run, set `CODEGRAPH` and `GORTEX` to the paths of the versions in the table, and `SPANNERCG` and `MADAR` to include those. The performance script also takes `GALPI`.

```sh
sh measure/others.sh target/measure-others outline
GALPI=target/release/galpi sh measure/perf.sh target/perf outline
```

The scripts keep indexes and reports outside the pinned source archives. `perf.sh` warms the file cache, repeats indexing in rotating tool order, and records the machine load alongside the results.
