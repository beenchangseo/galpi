//! Adding and removing a parameter: what is edited, what is left alone, and when nothing is written.
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use galpi::{
    change::{Change, What, change},
    index::{Index, Scan},
};

struct Repo(PathBuf);

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Repo {
    fn new(name: &str, files: &[(&str, &str)]) -> Repo {
        let dir = std::env::temp_dir().join(format!("galpi-change-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for (path, text) in files {
            let path = dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        assert!(Command::new("git").args(["init", "-q"]).current_dir(&dir).status().unwrap().success());
        Repo(fs::canonicalize(dir).unwrap())
    }

    fn index(&self) -> Index {
        let mut index = Index::open(&self.0, &self.0.join(".git/index.sqlite")).unwrap();
        index.sync(Scan::Everything).unwrap();
        index.settle_all().unwrap();
        index
    }

    fn ask(&self, asked: Change) -> Result<String, String> {
        let index = self.index();
        change(index.db(), index.root(), &asked).unwrap()
    }

    fn text(&self, path: &str) -> String {
        fs::read_to_string(self.0.join(path)).unwrap()
    }
}

fn add(name: &str, file: Option<&str>, position: Option<usize>, parameter: &str, argument: &str) -> Change {
    Change { name: name.into(), file: file.map(Into::into), position, what: What::Add { parameter: parameter.into(), argument: Some(argument.into()) } }
}

fn remove(name: &str, position: usize) -> Change {
    Change { name: name.into(), file: None, position: Some(position), what: What::Remove }
}

fn done(answer: &Result<String, String>) -> bool {
    answer.as_ref().unwrap().lines().last().unwrap().starts_with("complete:")
}

#[track_caller]
fn same(repo: &Repo, path: &str, expected: &str) {
    assert_eq!(repo.text(path), expected, "{path}");
}

#[test]
fn typescript_definitions_overrides_and_calls_get_the_parameter() {
    let repo = Repo::new(
        "ts",
        &[
            ("src/shape.ts", "export interface Shape {\n  area(unit: string): number;\n}\nexport abstract class Base implements Shape {\n  abstract area(unit: string): number;\n}\n"),
            ("src/circle.ts", "import { Base } from './shape';\nexport class Circle extends Base {\n  area(\n    unit: string,\n  ): number {\n    return 1;\n  }\n}\nexport class Other {\n  area(unit: string) { return 2; }\n}\n"),
            ("src/plain.js", "import { Circle } from './circle';\nexport class Small extends Circle {\n  area(unit) { return super.area(unit); }\n}\n"),
            (
                "src/app.ts",
                "import { Shape } from './shape';\nimport { Other } from './circle';\nexport function sum(a: Shape, b: Shape, o: Other, all: [string]) {\n  a.area(...all);\n  o.area('m');\n  return a.area(String(b.area('m'))) + a?.area(\n    'm',\n  );\n}\n",
            ),
        ],
    );
    let answer = repo.ask(add("Shape.area", Some("src/shape.ts"), Some(0), "origin: string", "'x'"));
    same(&repo, "src/shape.ts", "export interface Shape {\n  area(origin: string, unit: string): number;\n}\nexport abstract class Base implements Shape {\n  abstract area(origin: string, unit: string): number;\n}\n");
    assert!(repo.text("src/circle.ts").contains("  area(\n    origin: string,\n    unit: string,\n  ): number {"));
    assert!(repo.text("src/circle.ts").contains("  area(unit: string) { return 2; }"), "a class that does not implement it stays");
    same(&repo, "src/plain.js", "import { Circle } from './circle';\nexport class Small extends Circle {\n  area(origin, unit) { return super.area('x', unit); }\n}\n");
    let app = repo.text("src/app.ts");
    assert!(app.contains("  a.area('x', ...all);\n  o.area('m');\n  return a.area('x', String(b.area('x', 'm'))) + a?.area(\n    'x',\n    'm',\n  );\n"), "{app}");
    assert!(done(&answer), "{answer:?}");
    // The same again is a mistake.
    let before = repo.text("src/app.ts");
    let again = repo.ask(add("Shape.area", Some("src/shape.ts"), Some(0), "origin: string", "'x'"));
    assert!(again.unwrap_err().contains("already"));
    same(&repo, "src/app.ts", &before);
}

#[test]
fn a_parameter_at_the_end_follows_the_others_and_calls_that_leave_some_out_are_listed() {
    let repo = Repo::new(
        "last",
        &[
            ("src/lib.ts", "export function draw(a: number, b?: number, ...rest: number[]) {}\nexport const none = () => 1;\nexport class Pen {\n  constructor(a: number) {}\n}\n"),
            ("src/app.ts", "import { draw, none as nothing, Pen } from './lib';\ndraw(1);\ndraw(1, 2, 3);\nnothing();\n[1].forEach(nothing);\nnew Pen(1);\n"),
        ],
    );
    let refused = repo.ask(add("draw", None, None, "origin: string", "'x'")).unwrap_err();
    assert!(refused.contains("`position` 1"), "{refused}");
    let answer = repo.ask(add("draw", None, None, "origin?: string", "'x'"));
    assert!(repo.text("src/lib.ts").contains("draw(a: number, b?: number, origin?: string, ...rest: number[])"));
    assert!(repo.text("src/app.ts").contains("draw(1);\ndraw(1, 2, 'x', 3);\n"));
    let told = answer.as_ref().unwrap();
    assert!(!done(&answer) && told.contains("src/app.ts:2 | draw(1);   (a call that leaves out arguments before this one)"), "{told}");
    // A name of its own, an empty list, and a use that is no call.
    let answer = repo.ask(add("none", None, None, "origin: string", "'x'"));
    assert!(repo.text("src/lib.ts").contains("none = (origin: string) => 1"));
    assert!(repo.text("src/app.ts").contains("nothing('x');\n[1].forEach(nothing);"));
    let told = answer.as_ref().unwrap();
    assert!(!done(&answer) && told.contains("src/app.ts:5 | [1].forEach(nothing);   (passed on, not called)"), "{told}");
    assert!(repo.ask(add("Pen.constructor", None, None, "b: number", "1")).unwrap_err().contains("no constructors"));
}

#[test]
fn python_gives_by_name_what_cannot_be_given_by_place() {
    let repo = Repo::new(
        "py",
        &[
            ("app/base.py", "class Base:\n    def run(self, a, b=1, *args, **more):\n        return a\n\n    @classmethod\n    def make(cls):\n        return cls()\n"),
            (
                "app/main.py",
                "from app.base import Base\n\n\nclass Job(Base):\n    def run(self, a, b=1, *args, **more):\n        return Base.run(self, a)\n\n\ndef go(base: Base, rest):\n    base.run(1)\n    base.run(1, 2, 3)\n    base.run(a=1, **rest)\n    base.run(*rest)\n    Job().run(1)\n    print(f\"{base.run(1)} {Base.make()}\")\n",
            ),
        ],
    );
    let answer = repo.ask(add("Base.run", None, Some(1), "origin: str", "\"x\""));
    assert!(repo.text("app/base.py").contains("def run(self, a, origin: str, b=1, *args, **more):"));
    let main = repo.text("app/main.py");
    assert!(main.contains("def run(self, a, origin: str, b=1, *args, **more):\n        return Base.run(self, a, \"x\")"), "{main}");
    assert!(main.contains("base.run(1, \"x\")\n    base.run(1, \"x\", 2, 3)\n    base.run(origin=\"x\", a=1, **rest)\n    base.run(*rest, origin=\"x\")\n"), "{main}");
    assert!(main.contains("Job().run(1, \"x\")\n"), "{main}");
    // Before Python 3.12 a string cannot have its own quotes in the code inside it.
    assert!(main.contains("print(f\"{base.run(1, 'x')} {Base.make()}\")"), "{main}");
    assert!(done(&answer), "{answer:?}");
    assert!(done(&repo.ask(add("Base.make", None, None, "size: int", "2"))));
    assert!(repo.text("app/base.py").contains("def make(cls, size: int):"));
    assert!(repo.text("app/main.py").contains("{Base.make(2)}"));
    // Out again, by place and by name.
    assert!(done(&repo.ask(remove("Base.run", 1))));
    let main = repo.text("app/main.py");
    assert!(main.contains("base.run(1)\n    base.run(1, 2, 3)\n    base.run(a=1, **rest)\n    base.run(*rest)\n"), "{main}");
}

#[test]
fn go_writes_a_type_alone_where_the_others_are() {
    let repo = Repo::new(
        "go",
        &[
            ("go.mod", "module example.org/app\n\ngo 1.22\n"),
            ("shape/shape.go", "package shape\n\ntype Shape interface {\n\tArea(int, string) int\n}\n\ntype Circle struct{}\n\nfunc (c *Circle) Area(a int, b string) int { return a }\n\ntype Other struct{}\n\nfunc (o Other) Area(a int) int { return a }\n"),
            ("main.go", "package main\n\nimport \"example.org/app/shape\"\n\ntype held struct{ Shape shape.Shape }\n\nfunc sum(s shape.Shape, c *shape.Circle, o shape.Other, h held) int {\n\th.Shape.Area(4, \"m\")\n\t(*shape.Circle).Area(c, 5, \"m\")\n\treturn s.Area(1, \"m\") + c.Area(2, \"m\") + o.Area(3)\n}\n"),
        ],
    );
    let answer = repo.ask(add("Shape.Area", Some("shape/shape.go:4"), Some(0), "origin string", "\"x\""));
    let shape = repo.text("shape/shape.go");
    assert!(shape.contains("\tArea(string, int, string) int\n") && shape.contains("func (c *Circle) Area(origin string, a int, b string) int") && shape.contains("func (o Other) Area(a int) int"), "{shape}");
    // A field named like its type is no type.
    assert!(repo.text("main.go").contains("h.Shape.Area(\"x\", 4, \"m\")\n"), "{}", repo.text("main.go"));
    assert!(repo.text("main.go").contains("(*shape.Circle).Area(c, 5, \"m\")") && !done(&answer) || repo.text("main.go").contains("(*shape.Circle).Area(c, \"x\", 5, \"m\")"), "{}\n{answer:?}", repo.text("main.go"));
    assert!(repo.text("main.go").contains("return s.Area(\"x\", 1, \"m\") + c.Area(\"x\", 2, \"m\") + o.Area(3)"), "{}", repo.text("main.go"));
}

#[test]
fn java_leaves_the_other_overloads() {
    let repo = Repo::new(
        "java",
        &[
            ("src/app/Shape.java", "package app;\n\npublic interface Shape {\n    int area(int unit);\n\n    int area(int unit, String name);\n}\n"),
            ("src/app/Circle.java", "package app;\n\npublic class Circle implements Shape {\n    @Override\n    public int area(int unit) {\n        return area(unit, \"m\");\n    }\n\n    @Override\n    public int area(int unit, String name) {\n        return unit;\n    }\n}\n"),
            ("src/app/Main.java", "package app;\n\npublic class Main {\n    int sum(Shape shape, Circle circle) {\n        return shape.area(1) + shape.area(1, \"m\") + circle.area(next());\n    }\n\n    int next() {\n        return 1;\n    }\n}\n"),
        ],
    );
    let answer = repo.ask(add("Shape.area", Some("src/app/Shape.java:4"), Some(0), "String origin", "\"x\""));
    assert!(repo.text("src/app/Shape.java").contains("    int area(String origin, int unit);\n\n    int area(int unit, String name);"));
    assert!(repo.text("src/app/Circle.java").contains("area(String origin, int unit) {\n        return area(unit, \"m\");"));
    assert!(repo.text("src/app/Circle.java").contains("area(int unit, String name) {"));
    let main = repo.text("src/app/Main.java");
    assert!(answer.is_ok(), "{answer:?}");
    assert!(main.contains("shape.area(\"x\", 1) + shape.area(1, \"m\") + circle.area(\"x\", next())") && done(&answer), "{main}\n{answer:?}");
    // The type written as in another language does not parse, so nothing is written.
    let before = repo.text("src/app/Main.java");
    let refused = repo.ask(add("Main.next", None, None, "count: int", "1")).unwrap_err();
    assert!(refused.contains("would no longer parse"), "{refused}");
    same(&repo, "src/app/Main.java", &before);
}

#[test]
fn rust_passes_the_value_after_what_the_method_is_called_on() {
    let repo = Repo::new(
        "rust",
        &[
            ("Cargo.toml", "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
            (
                "src/lib.rs",
                "pub trait Shape {\n    fn area(&self, unit: u32) -> u32;\n}\n\npub struct Circle;\n\nimpl Shape for Circle {\n    fn area(&self, unit: u32) -> u32 {\n        unit\n    }\n}\n\npub fn sum(circle: &Circle, shape: &dyn Shape) -> u32 {\n    assert_eq!(circle.area(1), 1);\n    Shape::area(circle, 1) + shape.area(2)\n}\n",
            ),
        ],
    );
    let answer = repo.ask(add("Shape.area", None, Some(0), "origin: &str", "\"x\""));
    let lib = repo.text("src/lib.rs");
    assert!(lib.contains("    fn area(&self, origin: &str, unit: u32) -> u32;") && lib.contains("    fn area(&self, origin: &str, unit: u32) -> u32 {"), "{lib}");
    assert!(lib.contains("assert_eq!(circle.area(\"x\", 1), 1);\n    Shape::area(circle, \"x\", 1) + shape.area(\"x\", 2)"), "{lib}\n{answer:?}");
    assert!(done(&answer), "{answer:?}");
}

#[test]
fn what_an_argument_did_is_told_when_it_is_taken_out() {
    let repo = Repo::new("out", &[("src/lib.ts", "export function put(a: number, b: number) {}\nfunction next() { return 1; }\nput(1, next());\nput(\n  put(1, 2) as any,\n  2,\n);\n")]);
    let answer = repo.ask(remove("put", 1)).unwrap();
    same(&repo, "src/lib.ts", "export function put(a: number) {}\nfunction next() { return 1; }\nput(1);\nput(\n  put(1) as any,\n);\n");
    assert!(answer.contains("  3| put(1);   (took out `next()`)"), "{answer}");
    repo.ask(remove("put", 0)).unwrap();
    same(&repo, "src/lib.ts", "export function put() {}\nfunction next() { return 1; }\nput();\nput(\n  \n);\n");
}

#[test]
fn nothing_is_written_for_several_definitions_or_files_that_changed() {
    let files = [("src/a.ts", "export function twin() {}\ntwin();\n"), ("src/b.ts", "export function twin() {}\ntwin();\n")];
    let repo = Repo::new("twins", &files);
    let refused = repo.ask(add("twin", None, None, "a: number", "1")).unwrap_err();
    assert!(refused.contains("src/a.ts:1") && refused.contains("src/b.ts:1"), "{refused}");
    let index = repo.index();
    fs::write(repo.0.join("src/a.ts"), "// new\nexport function twin() {}\ntwin();\n").unwrap();
    let refused = change(index.db(), Path::new(&repo.0), &add("twin", Some("src/a.ts"), None, "a: number", "1")).unwrap().unwrap_err();
    assert!(refused.contains("changed after it was indexed"), "{refused}");
    same(&repo, "src/a.ts", "// new\nexport function twin() {}\ntwin();\n");
    drop(index);
    assert!(done(&repo.ask(add("twin", Some("src/a.ts"), None, "a: number", "1"))));
    same(&repo, "src/a.ts", "// new\nexport function twin(a: number) {}\ntwin(1);\n");
    same(&repo, "src/b.ts", files[1].1);
}

#[test]
fn functions_of_one_name_in_two_blocks_are_two_and_overloads_are_one() {
    let repo = Repo::new(
        "blocks",
        &[("src/a.ts", "describe('a', () => {\n  const make = (a: number) => a;\n  make(1);\n});\ndescribe('b', () => {\n  const make = (a: number) => a;\n  make(2);\n});\nexport function get(a: string): string;\nexport function get(a: number): number;\nexport function get(a: any): any { return a; }\nget(3);\n"), ("src/b.ts", "describe('b', () => {\n  const one: { put(a: number): void }[] = [];\n  const two: { put(a: number): void }[] = [];\n  for (const each of one) {\n    each.put(1);\n  }\n});\n")],
    );
    // The graph has one link for both.
    let answer = repo.ask(add("put", Some("src/b.ts:2"), None, "b: number", "9"));
    assert!(!done(&answer) && repo.text("src/b.ts").contains("each.put(1);") && answer.unwrap().contains("src/b.ts:5 | each.put(1);   (a call that may be of another"));
    assert!(repo.ask(add("make", None, None, "b: number", "9")).unwrap_err().contains("src/a.ts:6"));
    assert!(done(&repo.ask(add("make", Some("src/a.ts:6"), None, "b: number", "9"))));
    assert!(done(&repo.ask(add("get", None, None, "b: number", "9"))));
    same(
        &repo,
        "src/a.ts",
        "describe('a', () => {\n  const make = (a: number) => a;\n  make(1);\n});\ndescribe('b', () => {\n  const make = (a: number, b: number) => a;\n  make(2, 9);\n});\nexport function get(a: string, b: number): string;\nexport function get(a: number, b: number): number;\nexport function get(a: any, b: number): any { return a; }\nget(3, 9);\n",
    );
}

#[test]
fn what_may_implement_it_without_saying_so_is_told() {
    let repo = Repo::new(
        "unsaid",
        &[
            ("src/source.ts", "export interface Source {\n  read(limit: number): string[];\n}\nexport class File implements Source {\n  read(limit: number) { return []; }\n}\nexport class Radio {\n  read(limit: number) { return []; }\n}\n"),
            ("src/make.ts", "import { Source } from './source';\nexport function make(): Source {\n  return {\n    read(limit: number) { return ['x']; },\n  };\n}\nexport const use = (source: Source) => source.read(3);\n"),
            ("src/app/Count.java", "package app;\n\npublic interface Count {\n    int count(int limit);\n\n    default int twice() {\n        return 2 * count(1);\n    }\n}\n"),
            ("src/app/Main.java", "package app;\n\npublic class Main {\n    Count plus() {\n        return limit -> limit + 1;\n    }\n}\n"),
            ("src/app/Pair.java", "package app;\n\npublic interface Pair {\n    int left(int limit);\n\n    int right();\n}\n"),
        ],
    );
    let answer = repo.ask(add("Source.read", None, Some(0), "origin: string", "'x'"));
    let said = answer.as_ref().unwrap();
    assert!(said.contains("1 other definition, 1 object literal with it, which may implement it:\n  src/make.ts:4 | read(limit: number) { return ['x']; },"), "{said}");
    assert!(said.ends_with("all changed but the 1 object literal with it, if any implements it: look at those only") && !done(&answer), "{said}");
    let answer = repo.ask(add("Radio.read", None, Some(0), "origin: string", "'x'"));
    assert!(answer.as_ref().unwrap().contains("object literal"), "an object can stand for a class too: {answer:?}");
    let answer = repo.ask(add("Count.count", None, Some(0), "String origin", "\"x\""));
    assert!(answer.as_ref().unwrap().ends_with("all changed but lambdas and method references for `Count`, which no search for the name finds: look at those only"), "{answer:?}");
    assert!(repo.text("src/app/Count.java").contains("2 * count(\"x\", 1)"));
    let answer = repo.ask(add("Pair.left", None, Some(0), "String origin", "\"x\""));
    assert!(done(&answer), "no lambda can stand for one of two: {answer:?}");
}

#[test]
fn text_without_its_quotes_is_not_written_as_a_name() {
    let files = [
        ("src/a.ts", "export class Shape {\n  area(scale: number) { return scale; }\n}\nexport const use = (shape: Shape) => shape.area(2);\n"),
        ("src/b.ts", "export const web = 'web';\n"),
        ("go.mod", "module m\n\ngo 1.22\n"),
        ("g/g.go", "package g\n\ntype T struct{}\n\nfunc (t T) Walk(n int) int { return n }\n\nfunc Use(t T) int { return t.Walk(1) }\n"),
        ("p/p.py", "class P:\n    def go(self, n):\n        return n\n\n\ndef use(p: P):\n    return p.go(1)\n"),
        ("src/app/Main.java", "package app;\n\npublic class Main {\n    int one(int n) { return n; }\n\n    int two() { return one(1); }\n}\n"),
        ("Cargo.toml", "[package]\nname = \"r\"\n"),
        ("src/lib.rs", "pub struct R;\n\nimpl R {\n    pub fn run(&self, n: u8) -> u8 { n }\n}\n\npub fn call(r: R) -> u8 { r.run(1) }\n"),
    ];
    let repo = Repo::new("quotes", &files);
    for (name, parameter) in [("Shape.area", "origin: string"), ("T.Walk", "origin string"), ("P.go", "origin"), ("Main.one", "String origin"), ("R.run", "origin: &str")] {
        let answer = repo.ask(add(name, None, Some(0), parameter, "audit"));
        assert!(answer.as_ref().is_err_and(|why| why.contains("`\"audit\"`") && why.ends_with("Nothing was written.")), "{name}: {answer:?}");
    }
    for (path, text) in &files {
        same(&repo, path, text);
    }
    // Names that are known: of the language, of another file, of the parameter itself, and what is more than a name.
    for (name, parameter, argument) in [("T.Walk", "a *int", "nil"), ("P.go", "a", "None"), ("Main.one", "String a", "null"), ("R.run", "a: Option<u8>", "None"), ("Shape.area", "a: unknown", "undefined"), ("Shape.area", "b: string", "web"), ("Shape.area", "c: string", "c"), ("Shape.area", "d: string", "make()")] {
        let answer = repo.ask(add(name, None, Some(0), parameter, argument));
        assert!(done(&answer), "{name} {argument}: {answer:?}");
    }
}
