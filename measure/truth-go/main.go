// Truth side (Go): emits which declaration go/types resolved each called name to, and which folder each import resolved to
// (the call-link and import-link measurements).
// Usage: truth-go <repository folder> <output prefix>     measure/truth-go.sh runs it inside a container.
//
//	<prefix>.truth.jsonl    one line per call site. Same shape as calls-truth.py, so calls-compare.mjs reads it as is.
//	    file (f), line (l), name (n), called by bare name (x), always 0 (j), declaration found (r), has a declaration outside the repository (o), declarations (d).
//	    A declaration is [file, name, line, kind, is a definition, first line of the declaration, last line, is a package-level variable]; only in-repository ones are written.
//	<prefix>.imports.jsonl  one line per import, in the truth format measure/imports-compare.mjs reads.
//	    module folder (project), file (file), import path (spec), the package's folder in the repository (target, null if outside), whether go list found the package (r).
//	<prefix>.files.jsonl    one line per .go file on disk: module folder (project), file (file), why the type checker did not read it (why, "" if read).
//	<prefix>.fields.jsonl   one line per place a struct field is named, in the form measure/properties-compare.mjs reads: file, line, name,
//	    what the place is (k: `use` for x.name, `key` for a key of a struct literal), the declaration [file, line] if it is in the repository (d), whether it is outside it (o).
//	    A promoted field is written at the place the embedded struct declares it, and an embedded type is a field of its own name.
//	stderr: summary, count of unread files per reason, error count per package.
//
// All paths are relative to the repository folder, and the repository folder itself is ".". Lines count only line feeds; //line directives are not followed.
//
// The contract for counting call sites. The Go rule file must record the same sites with the same keys as this contract.
//
//  1. One ast.CallExpr is one site. Counted only when the callee (Fun), with parentheses and type arguments (IndexExpr, IndexListExpr) stripped,
//     is a single name (f(), x=1) or a selector expression (a.f(), pkg.F(), x=0).
//  2. The key is the file, the line where that last name is written, the name, and x. Not the line where the call expression starts.
//     Several calls with the same key on one line merge into one line listing every declaration (same as calls-truth.mjs).
//  3. Conversions T(x) and pkg.T(x) are sites and point at that type.
//  4. Built-in functions (len, append, new) and conversions to predeclared types (string(x)) are sites without in-repository declarations (r=true, o=true).
//     Declarations in the standard library and other modules work the same way.
//  5. Calls through function values (variables, parameters), variables holding method values, function-typed fields and interfaces are sites too.
//     What go/types gave that name is written: the variable, field, or method written in the interface. Implementing methods are not followed.
//  6. A method promoted from an embedded field is written at the place that method is declared.
//  7. Any other callee shape is not a site: function literals called in place (func(){}()), element calls (fs[i]()),
//     calls of a call's result (the outer one in f()()), conversions to unnamed types ([]byte(s), (*T)(p)).
//     Whether X[i] is a type argument or an element is decided by whether the type checker took i as a type.
//  8. If the type checker could not resolve the name, r=false (type errors, declarations in files excluded by build constraints).
//
// "Is a definition" (d[4]) follows calls-truth.mjs: functions, methods, methods written in interfaces and types are definitions.
// A variable is a definition only when it holds a function literal directly (var f = func(){}, f := func(){}). Fields and parameters are not.
//
// The files the type checker reads are those of one build configuration (GOOS, GOARCH and CGO_ENABLED=0 as set by measure/truth-go.sh).
// Each module (go.mod) is loaded separately, and a file belongs to the module of the nearest go.mod. go.work and replace are followed as the go command resolves them.
// Test files are loaded too (Tests). If a file is in both a package and its test variant, the answer of the first in ID order is used.
// Packages are loaded in batches. Only the batch's packages are checked down to function bodies; other files are checked with bodies stripped, declarations only.
// The answer does not depend on batch size (check.sh checks that batch size 1 gives the same answer).
// The repository's code is only read. go/packages gets the file list from go list, and type checking happens inside this process.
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

// Packages loaded at once. Declarations of packages outside the batch are re-checked per batch, so smaller is slower and uses less memory.
// Set with TRUTH_GO_BATCH. Lower it on machines with little memory.
var batch = 40

// [file, name, line, kind, is a definition, first line of the declaration, last line, is a package-level variable]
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

type place struct {
	File string   `json:"file"`
	Line int      `json:"line"`
	Name string   `json:"name"`
	K    string   `json:"k"`
	D    [][2]any `json:"d"`
	O    bool     `json:"o"`
}

type seen struct {
	Project *string `json:"project"`
	File    string  `json:"file"`
	Why     string  `json:"why"`
}

// The lines one declaration spans, and whether it holds a function literal directly.
type span struct {
	first, last int
	lit         bool
}

type truth struct {
	root    string
	modules map[string]bool   // folders with a go.mod
	files   []string          // .go files on disk
	failed  map[string]string // module folder → error go list gave
	queued  map[string]string // import path of packages queued for loading → folder
	pending []string          // packages not matched by ./... but imported. Loaded after all batches
	loaded  map[string]bool   // files the type checker read
	sites   map[siteKey]*site
	links   map[[2]string]link
	errors  map[string]string // package ID → error count and first error
	exprs   int               // call expressions in files read
	fields  []place           // places a field is named in files read
}

// Path relative to the repository folder. false if outside the repository.
func (t *truth) rel(path string) (string, bool) {
	if path == t.root {
		return ".", true
	}
	if !strings.HasPrefix(path, t.root+string(filepath.Separator)) {
		return "", false
	}
	return filepath.ToSlash(path[len(t.root)+1:]), true
}

// The folder of the module a folder belongs to: the nearest go.mod.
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
		// For symlinked files, look at the target; the go command reads symlinked .go files too. Symlinked folders are not entered, like the go command.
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

// Loads one module's packages in batches.
func (t *truth) load(dir string) int {
	listed, err := packages.Load(&packages.Config{Mode: packages.NeedName | packages.NeedFiles, Dir: dir}, "./...")
	if err != nil {
		t.failed[dir] = strings.TrimSpace(err.Error())
		return 0
	}
	// With go.work, ./... also matches packages of inner modules. Those are handled when their own module is loaded.
	t.queued = map[string]string{}
	for _, p := range listed {
		if p.PkgPath != "" && t.moduleOf(p.Dir) == dir {
			t.queued[p.PkgPath] = p.Dir
		}
	}
	if len(t.queued) == 0 {
		t.failed[dir] = "go list returned no packages for this module"
	}
	// Packages not matched by ./..., such as those under testdata, are put in pending by check if tests import them.
	for paths := sorted(t.queued); len(paths) > 0; paths = t.pending {
		t.pending = nil
		for at := 0; at < len(paths); at += batch {
			t.check(dir, paths[at:min(at+batch, len(paths))])
		}
	}
	return len(t.queued)
}

// Type-checks one batch of packages and records call sites and imports in that module's files.
func (t *truth) check(dir string, paths []string) {
	fset := token.NewFileSet()
	line := func(pos token.Pos) int { return fset.PositionFor(pos, false).Line }
	whole := map[string]bool{} // folders checked down to function bodies
	for _, path := range paths {
		whole[t.queued[path]] = true
	}
	// Lines spanned by declarations in in-repository files, collected before bodies are stripped. Files of other modules count as declarations too if inside the repository.
	spans := map[token.Pos]span{}
	var parsing sync.Mutex
	pkgs, err := packages.Load(&packages.Config{
		// With NeedDeps, go list type-checks dependencies from source without compiling them (-export=false).
		Mode: packages.NeedName | packages.NeedFiles | packages.NeedCompiledGoFiles | packages.NeedImports | packages.NeedDeps |
			packages.NeedTypes | packages.NeedSyntax | packages.NeedTypesInfo | packages.NeedModule,
		Dir:   dir,
		Tests: true,
		Fset:  fset,
		// Files outside the batch (standard library, other modules, other packages of the repository) are loaded with function bodies stripped.
		// Declaration types stay the same while memory and time drop. The type checker leaves errors for generic functions without bodies, init,
		// and imports used only in bodies. Errors of those packages are not counted.
		// go/packages reads several files at once, so spans is written under a lock.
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
	// Packages of this module the batch imported that were never queued are loaded later.
	// Test variants of the batch's packages (p_test, p.test) are already loaded even though their paths differ.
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

	// Maps what a name points at to one declaration line. false if it has no written place in the repository.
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
			// Calls are not counted in files with bodies stripped. Batch packages only have their own folder's files, so what lands here are generated files such as test mains.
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
			ast.Inspect(file, func(n ast.Node) bool {
				var name *ast.Ident
				kind := "use"
				switch n := n.(type) {
				case *ast.SelectorExpr:
					name = n.Sel
				case *ast.KeyValueExpr:
					name, _ = n.Key.(*ast.Ident)
					kind = "key"
				}
				if name == nil {
					return true
				}
				field, ok := p.TypesInfo.Uses[name].(*types.Var)
				if !ok || !field.IsField() {
					return true
				}
				row := place{File: here, Line: line(name.Pos()), Name: name.Name, K: kind, D: [][2]any{}}
				if at, inside := t.rel(fset.File(field.Pos()).Name()); inside {
					row.D = append(row.D, [2]any{at, line(field.Pos())})
				} else {
					row.O = true
				}
				t.fields = append(t.fields, row)
				return true
			})
		}
		if mine && len(p.Errors) > 0 {
			t.errors[p.ID] = fmt.Sprintf("%d errors, first: %s", len(p.Errors), p.Errors[0])
		}
	}
}

// Collects the lines each declaration in one file spans, so they can be found from a declared name's position.
func collect(file *ast.File, spans map[token.Pos]span, line func(token.Pos) int) {
	put := func(name *ast.Ident, from, to token.Pos, lit bool) {
		spans[name.Pos()] = span{line(from), line(to), lit}
	}
	// In declarations giving one value per name, is that name's value a function literal?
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
				// An ungrouped declaration starts on the line with its keyword (type, var).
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
			// Struct fields, methods written in interfaces, parameters.
			for _, name := range n.Names {
				put(name, n.Pos(), n.End(), false)
			}
		}
		return true
	})
}

// Why the type checker did not read a file.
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
	// build.Default reads GOOS, GOARCH and CGO_ENABLED from the environment: the same values go list used.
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
	// Modules without .go files are not loaded. Some repositories have empty go.mod files to cut a folder off from the outer module.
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
	sort.Slice(t.fields, func(i, j int) bool {
		a, b := t.fields[i], t.fields[j]
		if a.File != b.File {
			return a.File < b.File
		}
		if a.Line != b.Line {
			return a.Line < b.Line
		}
		return a.Name < b.Name
	})
	if err := write(prefix+".fields.jsonl", t.fields); err != nil {
		return err
	}
	// Every file read must be in the on-disk file list. Otherwise the file-finding rule disagrees with the go command.
	for _, here := range sorted(t.loaded) {
		if !listedOnDisk[here] {
			return fmt.Errorf("a file read is not in the on-disk file list: %s", here)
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
	// Peak memory of this process. Linux reports KB. What go list used is not included.
	var self syscall.Rusage
	syscall.Getrusage(syscall.RUSAGE_SELF, &self)
	fmt.Fprintf(os.Stderr, "%s: %d modules, %d packages, %d files on disk, %d files read, %d call expressions, %d call sites (%d in repository, %d outside, %d unresolved), %d imports (%d in repository) (%s, x/tools %s, %s/%s, batch %d, peak memory %dMB)\n",
		filepath.Base(prefix), len(t.modules), listed, len(t.files), len(t.loaded), t.exprs, len(sites), inside, outside, unresolved,
		len(links), linked, runtime.Version(), tools, build.Default.GOOS, build.Default.GOARCH, batch, self.Maxrss/1024)
	for _, why := range sorted(skipped) {
		fmt.Fprintf(os.Stderr, "  unread files %s: %d\n", why, skipped[why])
	}
	for _, dir := range sorted(t.failed) {
		project, _ := t.rel(dir)
		fmt.Fprintf(os.Stderr, "  could not load module %s: %s\n", project, t.failed[dir])
	}
	for _, id := range sorted(t.errors) {
		fmt.Fprintf(os.Stderr, "  package %s: %s\n", id, t.errors[id])
	}
	return nil
}

func main() {
	if len(os.Args) != 3 {
		fmt.Fprintln(os.Stderr, "usage: truth-go <repository folder> <output prefix>")
		os.Exit(2)
	}
	if err := run(os.Args[1], os.Args[2]); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}
