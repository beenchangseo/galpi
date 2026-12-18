// 끝에서 끝까지 Rust 로: 저장소를 걸어 코드 파일을 찾고, import 를 뽑고, 파일의 설정 파일을 찾아, import 를 푼다.
// 정답 쪽에서 받는 입력이 없다. 엔진이 실제로 하게 될 순서다.
// 사용: pipeline <저장소 폴더> <출력 jsonl>
//   auto   = 어느 설정 파일에도 안 적힌 파일에 가장 가까운 설정 파일을 적용
//   strict = 그런 파일에는 설정 파일을 적용하지 않음
use std::{
    env, fs,
    io::{BufWriter, Write},
    path::Path,
    time::Instant,
};

use import_resolve::{in_repo, options, walk_files};
use oxc_allocator::Allocator;
use oxc_ast::ast::{
    CallExpression, ExportAllDeclaration, ExportFromDeclaration, Expression, ImportDeclaration, ImportExpression,
    StringLiteral, TSExternalModuleReference, TSImportType,
};
use oxc_ast_visit::{Visit, walk};
use oxc_parser::Parser;
use oxc_resolver::{Resolver, TsconfigDiscovery};
use oxc_span::SourceType;
use serde::Serialize;

#[derive(Serialize)]
struct Import {
    spec: String,
    auto: Option<String>,
    strict: Option<String>,
}

#[derive(Serialize)]
struct FileOut {
    file: String,
    auto_project: Option<String>,
    strict_project: Option<String>,
    imports: Vec<Import>,
}

/// TypeScript 가 한 파일에서 모으는 것과 같은 범위의 import 문자열을 모은다.
/// import, export from, import(), import 타입, import = require(), 그리고 JavaScript 파일의 require().
struct Specs {
    javascript: bool,
    found: Vec<String>,
}

impl Specs {
    fn add(&mut self, spec: &str) {
        if !self.found.iter().any(|s| s == spec) {
            self.found.push(spec.to_string());
        }
    }

    fn add_literal(&mut self, literal: &StringLiteral<'_>) {
        if let Some(spec) = literal.value.as_str() {
            self.add(spec);
        }
    }
}

/// 문자열 리터럴이거나 `${}` 가 없는 템플릿 리터럴이면 그 글자.
fn literal<'e>(expr: &'e Expression<'_>) -> Option<&'e str> {
    match expr {
        Expression::StringLiteral(s) => s.value.as_str(),
        Expression::TemplateLiteral(t) if t.expressions.is_empty() && t.quasis.len() == 1 => {
            t.quasis[0].value.cooked.and_then(|cooked| cooked.as_str())
        }
        _ => None,
    }
}

impl<'a> Visit<'a> for Specs {
    fn visit_import_declaration(&mut self, it: &ImportDeclaration<'a>) {
        self.add_literal(&it.source);
    }

    fn visit_export_all_declaration(&mut self, it: &ExportAllDeclaration<'a>) {
        self.add_literal(&it.source);
    }

    fn visit_export_from_declaration(&mut self, it: &ExportFromDeclaration<'a>) {
        self.add_literal(&it.source);
    }

    fn visit_ts_external_module_reference(&mut self, it: &TSExternalModuleReference<'a>) {
        self.add_literal(&it.expression);
    }

    fn visit_ts_import_type(&mut self, it: &TSImportType<'a>) {
        self.add_literal(&it.source);
        walk::walk_ts_import_type(self, it);
    }

    fn visit_import_expression(&mut self, it: &ImportExpression<'a>) {
        if let Some(spec) = literal(&it.source) {
            self.add(spec);
        }
        walk::walk_import_expression(self, it);
    }

    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        if self.javascript
            && it.arguments.len() == 1
            && matches!(&it.callee, Expression::Identifier(id) if id.name == "require")
        {
            if let Some(spec) = it.arguments[0].as_expression().and_then(literal) {
                self.add(spec);
            }
        }
        walk::walk_call_expression(self, it);
    }
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let root = fs::canonicalize(&args[1]).expect("저장소 폴더");
    let mut out = BufWriter::new(fs::File::create(&args[2]).expect("출력 파일"));

    let started = Instant::now();
    let mut files = Vec::new();
    walk_files(&root, &mut files);
    files.sort();

    let auto = Resolver::new(options(TsconfigDiscovery::Auto));
    let strict = auto.clone_with_options(options(TsconfigDiscovery::AutoStrict));
    let project_of = |resolver: &Resolver, file: &Path| {
        resolver.find_tsconfig(file).ok().flatten().and_then(|config| in_repo(&root, config.path()))
    };

    let mut imports = 0;
    let mut unparsed = 0;
    for file in &files {
        let Ok(source) = fs::read_to_string(file) else { continue };
        let Ok(source_type) = SourceType::from_path(file) else { continue };
        let allocator = Allocator::default();
        let parsed = Parser::new(&allocator, &source, source_type).parse();
        if !parsed.diagnostics.is_empty() {
            unparsed += 1;
        }
        let mut specs = Specs { javascript: source_type.is_javascript(), found: Vec::new() };
        specs.visit_program(&parsed.program);
        imports += specs.found.len();

        let resolve = |resolver: &Resolver, spec: &str| {
            resolver.resolve_dts(file, spec).ok().and_then(|r| in_repo(&root, r.path()))
        };
        let line = FileOut {
            file: in_repo(&root, file).expect("저장소 안의 파일"),
            auto_project: project_of(&auto, file),
            strict_project: project_of(&strict, file),
            imports: specs
                .found
                .iter()
                .map(|spec| Import { auto: resolve(&auto, spec), strict: resolve(&strict, spec), spec: spec.clone() })
                .collect(),
        };
        serde_json::to_writer(&mut out, &line).expect("쓰기");
        out.write_all(b"\n").expect("쓰기");
    }
    out.flush().expect("쓰기");
    eprintln!(
        "{}: 파일 {}개, import {}건, 문법 오류가 난 파일 {}개, {:.2}초 (찾기, 읽기, 뽑기, 두 방식으로 풀기)",
        root.file_name().and_then(|n| n.to_str()).unwrap_or(""),
        files.len(),
        imports,
        unparsed,
        started.elapsed().as_secs_f64()
    );
}
