// 정답 쪽(Go): go/types 가 호출마다 부르는 이름을 어느 선언으로 풀었는지, import 마다 어느 폴더로 풀었는지 낸다
// (docs/design.md 2절 "호출 연결의 측정", 3절 "측정").
// 사용: truth-go <저장소 폴더> <결과 앞머리>     measure/truth-go.sh 가 컨테이너 안에서 돌린다.
//
//	<앞머리>.truth.jsonl    호출하는 곳마다 한 줄. calls-truth.py 와 같은 꼴이라 calls-compare.mjs 가 그대로 읽는다.
//	    파일(f), 줄(l), 이름(n), 이름만으로 불렀는지(x), 언제나 0(j), 선언을 찾았는지(r), 저장소 밖 선언이 있는지(o), 선언들(d).
//	    선언은 [파일, 이름, 줄, 종류, 정의인가, 선언의 첫 줄, 끝 줄, 패키지 맨 바깥의 변수인가] 이고 저장소 안의 것만 적는다.
//	<앞머리>.imports.jsonl  import 마다 한 줄. prototypes/import-resolve/compare.mjs 가 읽는 정답의 꼴이다.
//	    모듈 폴더(project), 파일(file), import 경로(spec), 그 패키지의 저장소 안 폴더(target, 저장소 밖이면 null), go list 가 패키지를 찾았는지(r).
//	<앞머리>.files.jsonl    디스크의 .go 파일마다 한 줄: 모듈 폴더(project), 파일(file), 타입 검사기가 읽지 않은 까닭(why, 읽었으면 "").
//	표준 오류: 요약, 읽지 않은 파일의 까닭별 수, 패키지별 오류 수.
//
// 경로는 모두 저장소 폴더 기준이고 저장소 폴더 자체는 "." 이다. 줄은 줄바꿈 문자만 세고 //line 지시문은 따르지 않는다.
//
// 호출하는 곳을 세는 계약. Go 규칙 파일은 이 계약과 같은 자리를 같은 열쇠로 적어야 한다.
//
//  1. ast.CallExpr 하나가 한 자리다. 부르는 식(Fun)에서 괄호와 타입 인자(IndexExpr, IndexListExpr)를 벗긴 것이
//     이름 하나(f(), x=1)거나 선택 식(a.f(), pkg.F(), x=0)일 때만 센다.
//  2. 열쇠는 파일, 그 마지막 이름이 적힌 줄, 그 이름, x 다. 호출 식이 시작한 줄이 아니다.
//     열쇠가 같은 호출이 한 줄에 여럿이면 한 줄로 합치고 선언을 모두 적는다(calls-truth.mjs 와 같다).
//  3. 변환 T(x), pkg.T(x) 는 자리이고 그 타입을 가리킨다.
//  4. 내장 함수(len, append, new)와 미리 선언된 타입으로의 변환(string(x))은 자리이고 저장소 안 선언이 없다(r=true, o=true).
//     표준 라이브러리와 다른 모듈의 선언도 같다.
//  5. 함수 값(변수, 매개변수), 메서드 값을 담은 변수, 함수 타입 필드, 인터페이스를 거친 호출도 자리다.
//     go/types 가 그 이름에 준 것을 적는다: 변수, 필드, 인터페이스에 적힌 메서드. 구현한 메서드로 따라가지 않는다.
//  6. 끼워 넣은 필드에서 올라온 메서드는 그 메서드를 적은 자리를 적는다.
//  7. 부르는 식이 그 밖의 꼴이면 자리가 아니다: 그 자리에서 부른 함수 리터럴(func(){}()), 원소를 부른 호출(fs[i]()),
//     호출이 돌려준 값을 부른 호출(f()() 의 바깥쪽), 이름 없는 타입으로의 변환([]byte(s), (*T)(p)).
//     X[i] 가 타입 인자인지 원소인지는 타입 검사기가 i 를 타입으로 봤는지로 가린다.
//  8. 타입 검사기가 이름을 풀지 못했으면 r=false 다(타입 오류, 빌드 조건으로 빠진 파일의 선언).
//
// 정의인가(d[4])는 calls-truth.mjs 의 뜻을 따른다: 함수, 메서드, 인터페이스에 적힌 메서드, 타입이 정의다.
// 변수는 함수 리터럴을 바로 담았을 때만 정의다(var f = func(){}, f := func(){}). 필드와 매개변수는 정의가 아니다.
//
// 타입 검사기가 읽는 파일은 빌드 설정 하나(measure/truth-go.sh 가 정한 GOOS, GOARCH, CGO_ENABLED=0)의 것이다.
// 모듈(go.mod)마다 따로 올리고 파일은 가장 가까운 go.mod 의 모듈에 속한다. go.work 와 replace 는 go 명령이 푸는 대로 따른다.
// 시험 파일도 올린다(Tests). 한 파일이 패키지와 그 시험용 변형에 함께 들면 ID 순으로 먼저 온 것의 답을 쓴다.
// 패키지는 묶음으로 나눠 올린다. 묶음의 패키지만 함수 본문까지 검사하고 그 밖의 파일은 본문을 떼고 선언만 검사한다.
// 답은 묶음 크기와 무관하다(check.sh 가 묶음 크기 1 로도 같은 답인지 본다).
// 저장소의 코드는 읽기만 한다. go/packages 는 go list 로 파일 목록을 받고 타입 검사는 이 프로세스 안에서 한다.
package main

import (
	"bufio"
	"encoding/json"
	"fmt"
	"go/ast"
	"go/build"
	"go/build/constraint"
	"go/parser"
	"go/token"
	"go/types"
	"io/fs"
	"os"
	"path/filepath"
	"runtime"
	"runtime/debug"
	"sort"
	"strconv"
	"strings"
	"sync"
	"syscall"

	"golang.org/x/tools/go/packages"
)

// 한 번에 올리는 패키지 수. 묶음 밖 패키지의 선언을 묶음마다 다시 검사하므로 작을수록 느리고 메모리를 덜 쓴다.
// TRUTH_GO_BATCH 로 바꾼다. 메모리가 작은 장비에서 줄인다.
var batch = 40

// [파일, 이름, 줄, 종류, 정의인가, 선언의 첫 줄, 끝 줄, 패키지 맨 바깥의 변수인가]
type decl [8]any

type siteKey struct {
	file    string
	line    int
	name    string
	lexical int
}

type site struct {
	F string `json:"f"`
	L int    `json:"l"`
	N string `json:"n"`
	X int    `json:"x"`
	J int    `json:"j"`
	R bool   `json:"r"`
	O bool   `json:"o"`
	D []decl `json:"d"`
}

type link struct {
	Project string  `json:"project"`
	File    string  `json:"file"`
	Spec    string  `json:"spec"`
	Target  *string `json:"target"`
	R       bool    `json:"r"`
}

type seen struct {
	Project *string `json:"project"`
	File    string  `json:"file"`
	Why     string  `json:"why"`
}

// 선언 하나가 차지한 줄과, 함수 리터럴을 바로 담았는지.
type span struct {
	first, last int
	lit         bool
}

type truth struct {
	root    string
	modules map[string]bool   // go.mod 가 있는 폴더
	files   []string          // 디스크의 .go 파일
	failed  map[string]string // 모듈 폴더 → go list 가 낸 오류
	queued  map[string]string // 올리기로 한 패키지의 import 경로 → 폴더
	pending []string          // ./... 에 걸리지 않았지만 가져다 쓰인 패키지. 묶음을 다 올린 뒤 올린다
	loaded  map[string]bool   // 타입 검사기가 읽은 파일
	sites   map[siteKey]*site
	links   map[[2]string]link
	errors  map[string]string // 패키지 ID → 오류 수와 첫 오류
	exprs   int               // 읽은 파일의 호출 식 수
}

// 저장소 폴더 기준 경로. 저장소 밖이면 false 다.
func (t *truth) rel(path string) (string, bool) {
	if path == t.root {
		return ".", true
	}
	if !strings.HasPrefix(path, t.root+string(filepath.Separator)) {
		return "", false
	}
	return filepath.ToSlash(path[len(t.root)+1:]), true
}

// 폴더가 속한 모듈의 폴더. 가장 가까운 go.mod 다.
func (t *truth) moduleOf(dir string) string {
	for ; ; dir = filepath.Dir(dir) {
		if t.modules[dir] {
			return dir
		}
		if dir == t.root || len(dir) <= len(t.root) {
			return ""
		}
	}
}

func (t *truth) walk() error {
	return filepath.WalkDir(t.root, func(path string, entry fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		name := entry.Name()
		if entry.IsDir() {
			if path != t.root && strings.HasPrefix(name, ".") {
				return filepath.SkipDir
			}
			return nil
		}
		// 링크된 파일은 가리킨 것을 본다. go 명령도 링크된 .go 파일을 읽는다. 링크된 폴더는 go 명령처럼 들어가지 않는다.
		if info, err := os.Stat(path); err != nil || !info.Mode().IsRegular() {
			return nil
		}
		switch {
		case name == "go.mod":
			t.modules[filepath.Dir(path)] = true
		case strings.HasSuffix(name, ".go"):
			t.files = append(t.files, path)
		}
		return nil
	})
}

// 모듈 하나의 패키지를 묶음으로 나눠 올린다.
func (t *truth) load(dir string) int {
	listed, err := packages.Load(&packages.Config{Mode: packages.NeedName | packages.NeedFiles, Dir: dir}, "./...")
	if err != nil {
		t.failed[dir] = strings.TrimSpace(err.Error())
		return 0
	}
	// go.work 가 있으면 ./... 에 안쪽 모듈의 패키지도 걸린다. 그 패키지는 제 모듈을 올릴 때 본다.
	t.queued = map[string]string{}
	for _, p := range listed {
		if p.PkgPath != "" && t.moduleOf(p.Dir) == dir {
			t.queued[p.PkgPath] = p.Dir
		}
	}
	if len(t.queued) == 0 {
		t.failed[dir] = "go list 가 이 모듈의 패키지를 하나도 내지 않았다"
	}
	// testdata 아래처럼 ./... 에 걸리지 않는 패키지도 시험이 가져다 쓰면 check 가 pending 에 넣는다.
	for paths := sorted(t.queued); len(paths) > 0; paths = t.pending {
		t.pending = nil
		for at := 0; at < len(paths); at += batch {
			t.check(dir, paths[at:min(at+batch, len(paths))])
		}
	}
	return len(t.queued)
}

// 패키지 묶음 하나를 타입 검사해 그 모듈의 파일에서 호출하는 곳과 import 를 적는다.
func (t *truth) check(dir string, paths []string) {
	fset := token.NewFileSet()
	line := func(pos token.Pos) int { return fset.PositionFor(pos, false).Line }
	whole := map[string]bool{} // 함수 본문까지 검사할 폴더
	for _, path := range paths {
		whole[t.queued[path]] = true
	}
	// 저장소 안 파일의 선언이 차지한 줄. 본문을 떼기 전에 모은다. 다른 모듈의 파일이어도 저장소 안이면 선언으로 적는다.
	spans := map[token.Pos]span{}
	var parsing sync.Mutex
	pkgs, err := packages.Load(&packages.Config{
		// NeedDeps 가 있어야 go list 가 의존 패키지를 컴파일하지 않고(-export=false) 소스로 타입 검사한다.
		Mode: packages.NeedName | packages.NeedFiles | packages.NeedCompiledGoFiles | packages.NeedImports | packages.NeedDeps |
			packages.NeedTypes | packages.NeedSyntax | packages.NeedTypesInfo | packages.NeedModule,
		Dir:   dir,
		Tests: true,
		Fset:  fset,
		// 묶음 밖 파일(표준 라이브러리, 다른 모듈, 저장소의 다른 패키지)은 함수 본문을 떼고 올린다.
		// 선언의 타입은 그대로고 메모리와 시간이 준다. 본문 없는 제네릭 함수와 init, 본문에서만 쓴 import 에는
		// 타입 검사기가 오류를 남긴다. 그 패키지의 오류는 세지 않는다.
		// go/packages 는 파일을 여러 개 함께 읽으므로 spans 는 잠그고 쓴다.
		ParseFile: func(fset *token.FileSet, name string, src []byte) (*ast.File, error) {
			file, err := parser.ParseFile(fset, name, src, parser.AllErrors|parser.SkipObjectResolution)
			if file == nil {
				return file, err
			}
			_, inside := t.rel(name)
			if inside {
				parsing.Lock()
				collect(file, spans, line)
				parsing.Unlock()
			}
			if !inside || !whole[filepath.Dir(name)] {
				for _, d := range file.Decls {
					if fn, ok := d.(*ast.FuncDecl); ok {
						fn.Body = nil
					}
				}
			}
			return file, err
		},
	}, paths...)
	if err != nil {
		t.failed[dir] = strings.TrimSpace(err.Error())
		return
	}
	// 묶음이 가져다 쓴 이 모듈의 패키지 가운데 올리기로 한 적 없는 것을 나중에 올린다.
	// 묶음의 패키지에 딸린 시험용 변형(p_test, p.test)은 경로가 달라도 이미 올린 것이다.
	roots := map[*packages.Package]bool{}
	for _, p := range pkgs {
		roots[p] = true
	}
	packages.Visit(pkgs, nil, func(p *packages.Package) {
		if _, known := t.queued[p.PkgPath]; known || roots[p] || p.Dir == "" || t.moduleOf(p.Dir) != dir {
			return
		}
		if _, inside := t.rel(p.Dir); inside {
			t.queued[p.PkgPath] = p.Dir
			t.pending = append(t.pending, p.PkgPath)
		}
	})
	sort.Strings(t.pending)

	// 이름이 가리킨 것을 선언 한 줄로 옮긴다. 저장소 안에 적힌 자리가 없으면 false 다.
	declared := func(obj types.Object) (decl, bool) {
		pos := obj.Pos()
		if !pos.IsValid() {
			return decl{}, false
		}
		file, inside := t.rel(fset.File(pos).Name())
		if !inside {
			return decl{}, false
		}
		at, found := spans[pos]
		if !found {
			at = span{line(pos), line(pos), false}
		}
		kind, defines, top := "Other", false, 0
		switch obj := obj.(type) {
		case *types.Func:
			kind, defines = "Func", true
			if recv := obj.Signature().Recv(); recv != nil {
				kind = "Method"
				if types.IsInterface(recv.Type()) {
					kind = "InterfaceMethod"
				}
			}
		case *types.TypeName:
			kind, defines = "Type", true
			if _, param := obj.Type().(*types.TypeParam); param {
				kind, defines = "TypeParam", false
			}
		case *types.Var:
			switch {
			case obj.IsField():
				kind = "Field"
			case obj.Pkg() != nil && obj.Parent() == obj.Pkg().Scope():
				kind, defines, top = "Var", at.lit, 1
			default:
				kind, defines = "Local", at.lit
			}
		}
		return decl{file, obj.Name(), line(pos), kind, defines, at.first, at.last, top}, true
	}

	sort.Slice(pkgs, func(i, j int) bool { return pkgs[i].ID < pkgs[j].ID })
	project, _ := t.rel(dir)
	for _, p := range pkgs {
		if p.TypesInfo == nil {
			continue
		}
		mine := false
		for _, file := range p.Syntax {
			path := fset.File(file.FileStart).Name()
			here, inside := t.rel(path)
			// 본문을 뗀 파일에서는 호출을 세지 않는다. 묶음의 패키지는 제 폴더의 파일뿐이라 여기 걸리는 것은 시험용 main 같은 생성 파일이다.
			if !inside || !whole[filepath.Dir(path)] || t.moduleOf(filepath.Dir(path)) != dir {
				continue
			}
			mine = true
			if t.loaded[here] {
				continue
			}
			t.loaded[here] = true
			for _, spec := range file.Imports {
				to, err := strconv.Unquote(spec.Path.Value)
				if err != nil {
					continue
				}
				row := link{Project: project, File: here, Spec: to}
				if imported := p.Imports[to]; imported != nil && imported.Dir != "" {
					row.R = true
					if target, inside := t.rel(imported.Dir); inside {
						row.Target = &target
					}
				}
				t.links[[2]string{here, to}] = row
			}
			ast.Inspect(file, func(n ast.Node) bool {
				call, ok := n.(*ast.CallExpr)
				if !ok {
					return true
				}
				t.exprs++
				fun := ast.Unparen(call.Fun)
				switch indexed := fun.(type) {
				case *ast.IndexListExpr:
					fun = ast.Unparen(indexed.X)
				case *ast.IndexExpr:
					if index, ok := p.TypesInfo.Types[indexed.Index]; ok && index.IsType() {
						fun = ast.Unparen(indexed.X)
					}
				}
				var called *ast.Ident
				lexical := 0
				switch fun := fun.(type) {
				case *ast.Ident:
					called, lexical = fun, 1
				case *ast.SelectorExpr:
					called = fun.Sel
				default:
					return true
				}
				key := siteKey{here, line(called.Pos()), called.Name, lexical}
				row := t.sites[key]
				if row == nil {
					row = &site{F: key.file, L: key.line, N: key.name, X: key.lexical, D: []decl{}}
					t.sites[key] = row
				}
				obj := p.TypesInfo.Uses[called]
				if obj == nil {
					return true
				}
				row.R = true
				found, inside := declared(obj)
				if !inside {
					row.O = true
					return true
				}
				for _, d := range row.D {
					if d == found {
						return true
					}
				}
				row.D = append(row.D, found)
				return true
			})
		}
		if mine && len(p.Errors) > 0 {
			t.errors[p.ID] = fmt.Sprintf("오류 %d건, 첫 오류: %s", len(p.Errors), p.Errors[0])
		}
	}
}

// 파일 하나의 선언이 차지한 줄을 선언한 이름의 자리로 찾을 수 있게 모은다.
func collect(file *ast.File, spans map[token.Pos]span, line func(token.Pos) int) {
	put := func(name *ast.Ident, from, to token.Pos, lit bool) {
		spans[name.Pos()] = span{line(from), line(to), lit}
	}
	// 이름마다 값을 하나씩 적은 선언에서 그 이름의 값이 함수 리터럴인가.
	holds := func(values []ast.Expr, names, at int) bool {
		if len(values) != names {
			return false
		}
		_, lit := ast.Unparen(values[at]).(*ast.FuncLit)
		return lit
	}
	ast.Inspect(file, func(n ast.Node) bool {
		switch n := n.(type) {
		case *ast.FuncDecl:
			put(n.Name, n.Pos(), n.End(), false)
		case *ast.GenDecl:
			for _, spec := range n.Specs {
				// 괄호로 묶지 않은 선언은 키워드(type, var)가 선 줄부터다.
				from := spec.Pos()
				if !n.Lparen.IsValid() {
					from = n.Pos()
				}
				switch spec := spec.(type) {
				case *ast.TypeSpec:
					put(spec.Name, from, spec.End(), false)
				case *ast.ValueSpec:
					for at, name := range spec.Names {
						put(name, from, spec.End(), holds(spec.Values, len(spec.Names), at))
					}
				}
			}
		case *ast.AssignStmt:
			if n.Tok == token.DEFINE {
				for at, left := range n.Lhs {
					if name, ok := left.(*ast.Ident); ok {
						put(name, n.Pos(), n.End(), holds(n.Rhs, len(n.Lhs), at))
					}
				}
			}
		case *ast.Field:
			// 구조체 필드, 인터페이스에 적힌 메서드, 매개변수.
			for _, name := range n.Names {
				put(name, n.Pos(), n.End(), false)
			}
		}
		return true
	})
}

// 타입 검사기가 읽지 않은 파일의 까닭.
func (t *truth) why(path string) string {
	dir := t.moduleOf(filepath.Dir(path))
	if dir == "" {
		return "no module"
	}
	parts := strings.Split(filepath.ToSlash(path[len(dir)+1:]), "/")
	name := parts[len(parts)-1]
	for _, part := range parts[:len(parts)-1] {
		if part == "vendor" {
			return "vendor"
		}
		if part == "testdata" || part[0] == '_' {
			return "ignored dir"
		}
	}
	if name[0] == '_' || name[0] == '.' {
		return "ignored file"
	}
	file, err := parser.ParseFile(token.NewFileSet(), path, nil, parser.ImportsOnly|parser.ParseComments)
	if err != nil {
		return "syntax error"
	}
	for _, group := range file.Comments {
		if group.Pos() > file.Package {
			break
		}
		for _, comment := range group.List {
			if !constraint.IsGoBuild(comment.Text) {
				continue
			}
			if expr, err := constraint.Parse(comment.Text); err == nil && expr.String() == "ignore" {
				return "go:build ignore"
			}
		}
	}
	// build.Default 는 GOOS, GOARCH, CGO_ENABLED 를 환경에서 읽는다. go list 가 쓴 것과 같은 값이다.
	if match, err := build.Default.MatchFile(filepath.Dir(path), name); err == nil && !match {
		return "build constraint"
	}
	for _, spec := range file.Imports {
		if spec.Path.Value == `"C"` {
			return "cgo"
		}
	}
	if t.failed[dir] != "" {
		return "module error"
	}
	return "unknown"
}

func sorted[V any](m map[string]V) []string {
	keys := make([]string, 0, len(m))
	for key := range m {
		keys = append(keys, key)
	}
	sort.Strings(keys)
	return keys
}

func write[T any](path string, rows []T) error {
	out, err := os.Create(path)
	if err != nil {
		return err
	}
	buffered := bufio.NewWriter(out)
	encoder := json.NewEncoder(buffered)
	encoder.SetEscapeHTML(false)
	for _, row := range rows {
		if err := encoder.Encode(row); err != nil {
			return err
		}
	}
	if err := buffered.Flush(); err != nil {
		return err
	}
	return out.Close()
}

func run(repo, prefix string) error {
	root, err := filepath.Abs(repo)
	if err != nil {
		return err
	}
	if root, err = filepath.EvalSymlinks(root); err != nil {
		return err
	}
	if size, err := strconv.Atoi(os.Getenv("TRUTH_GO_BATCH")); err == nil && size > 0 {
		batch = size
	}
	t := &truth{
		root: root, modules: map[string]bool{}, failed: map[string]string{}, loaded: map[string]bool{},
		sites: map[siteKey]*site{}, links: map[[2]string]link{}, errors: map[string]string{},
	}
	if err := t.walk(); err != nil {
		return err
	}
	// .go 파일이 없는 모듈은 올리지 않는다. 폴더를 바깥 모듈에서 떼어 놓으려고 둔 빈 go.mod 가 있다.
	owns := map[string]bool{}
	for _, path := range t.files {
		owns[t.moduleOf(filepath.Dir(path))] = true
	}
	listed := 0
	for _, dir := range sorted(t.modules) {
		if owns[dir] {
			listed += t.load(dir)
		}
	}

	sites := make([]*site, 0, len(t.sites))
	inside, outside, unresolved := 0, 0, 0
	for _, row := range t.sites {
		sort.Slice(row.D, func(i, j int) bool {
			a, b := row.D[i], row.D[j]
			if a[0] != b[0] {
				return a[0].(string) < b[0].(string)
			}
			if a[2] != b[2] {
				return a[2].(int) < b[2].(int)
			}
			return a[1].(string) < b[1].(string)
		})
		switch {
		case len(row.D) > 0:
			inside++
		case row.R:
			outside++
		default:
			unresolved++
		}
		sites = append(sites, row)
	}
	sort.Slice(sites, func(i, j int) bool {
		a, b := sites[i], sites[j]
		if a.F != b.F {
			return a.F < b.F
		}
		if a.L != b.L {
			return a.L < b.L
		}
		if a.N != b.N {
			return a.N < b.N
		}
		return a.X < b.X
	})
	if err := write(prefix+".truth.jsonl", sites); err != nil {
		return err
	}

	links := make([]link, 0, len(t.links))
	linked := 0
	for _, row := range t.links {
		if row.Target != nil {
			linked++
		}
		links = append(links, row)
	}
	sort.Slice(links, func(i, j int) bool {
		if links[i].File != links[j].File {
			return links[i].File < links[j].File
		}
		return links[i].Spec < links[j].Spec
	})
	if err := write(prefix+".imports.jsonl", links); err != nil {
		return err
	}

	sort.Strings(t.files)
	files := make([]seen, 0, len(t.files))
	skipped := map[string]int{}
	listedOnDisk := map[string]bool{}
	for _, path := range t.files {
		here, _ := t.rel(path)
		listedOnDisk[here] = true
		row := seen{File: here}
		if dir := t.moduleOf(filepath.Dir(path)); dir != "" {
			project, _ := t.rel(dir)
			row.Project = &project
		}
		if !t.loaded[here] {
			row.Why = t.why(path)
			skipped[row.Why]++
		}
		files = append(files, row)
	}
	if err := write(prefix+".files.jsonl", files); err != nil {
		return err
	}
	// 읽은 파일은 모두 디스크의 파일 목록에 있어야 한다. 없으면 파일을 찾는 규칙이 go 명령과 어긋난 것이다.
	for _, here := range sorted(t.loaded) {
		if !listedOnDisk[here] {
			return fmt.Errorf("읽은 파일이 디스크의 파일 목록에 없다: %s", here)
		}
	}

	tools := "?"
	if info, ok := debug.ReadBuildInfo(); ok {
		for _, dep := range info.Deps {
			if dep.Path == "golang.org/x/tools" {
				tools = dep.Version
			}
		}
	}
	// 이 프로세스가 가장 많이 쓴 메모리. 리눅스는 KB 로 준다. go list 가 쓴 것은 들지 않는다.
	var self syscall.Rusage
	syscall.Getrusage(syscall.RUSAGE_SELF, &self)
	fmt.Fprintf(os.Stderr, "%s: 모듈 %d개, 패키지 %d개, 디스크의 파일 %d개, 읽은 파일 %d개, 호출 식 %d개, 호출하는 곳 %d개(저장소 안 %d, 저장소 밖 %d, 풀지 못함 %d), import %d건(저장소 안 %d) (%s, x/tools %s, %s/%s, 묶음 %d, 메모리 최고 %dMB)\n",
		filepath.Base(prefix), len(t.modules), listed, len(t.files), len(t.loaded), t.exprs, len(sites), inside, outside, unresolved,
		len(links), linked, runtime.Version(), tools, build.Default.GOOS, build.Default.GOARCH, batch, self.Maxrss/1024)
	for _, why := range sorted(skipped) {
		fmt.Fprintf(os.Stderr, "  읽지 않은 파일 %s: %d개\n", why, skipped[why])
	}
	for _, dir := range sorted(t.failed) {
		project, _ := t.rel(dir)
		fmt.Fprintf(os.Stderr, "  모듈 %s 를 올리지 못함: %s\n", project, t.failed[dir])
	}
	for _, id := range sorted(t.errors) {
		fmt.Fprintf(os.Stderr, "  패키지 %s: %s\n", id, t.errors[id])
	}
	return nil
}

func main() {
	if len(os.Args) != 3 {
		fmt.Fprintln(os.Stderr, "사용: truth-go <저장소 폴더> <결과 앞머리>")
		os.Exit(2)
	}
	if err := run(os.Args[1], os.Args[2]); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}
