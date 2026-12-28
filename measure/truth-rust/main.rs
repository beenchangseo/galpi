// Truth side (Rust): emits which declaration rust-analyzer resolved each called name to, and which file each mod and use resolved to
// (the call-link and import-link measurements).
// Usage: truth-rust <repository folder> <output prefix> <sysroot folder> <configs>     measure/truth-rust.sh runs it.
//
//	<prefix>.truth.jsonl    one line per call site. Same shape as the Go truth (measure/truth-go), so calls-compare.mjs reads it as is.
//	    file (f), line (l), name (n), called by bare name (x), always 0 (j), declaration found (r), has a declaration outside the repository (o), declarations (d).
//	    A declaration is [file, name, line, kind, is a definition, first line of the declaration, last line, is a module-level value]; only in-repository ones are written.
//	    Rust adds two fields: m=1 if the site is written inside a macro call's arguments, and, if r=false, the reason it was not resolved (u).
//	<prefix>.imports.jsonl  one line per `mod name;` and per use leaf, in the truth format measure/imports-compare.mjs reads.
//	    package folder (project), file (file), written path (spec), the in-repository file declaring that item (target), whether the analyzer resolved it (r).
//	    target is null if outside the repository or unresolved. m and u are written as for calls.
//	<prefix>.files.jsonl    one line per .rs file on disk: package folder (project), file (file), crate (crate), target kind (target),
//	    number of items not enabled in any config (off), why the analyzer did not read it (why, "" if read).
//	<prefix>.fields.jsonl   one line per place a named field is named, in the form measure/properties-compare.mjs reads: file, line, name,
//	    what the place is (k: `use` for x.name, `key` for a field of a struct expression or struct pattern, shorthand too),
//	    the declarations [file, line of the declared name] in the repository (d), whether one is outside it (o). Neither if the analyzer resolved it in no config.
//	    Tuple fields (x.0) are not written. A place in a macro expansion is written only if the name stands in the file's own text,
//	    and not where that name is the one that declares the field (what pin_project! makes of a struct names each field with the name the struct gives it).
//	    A field a macro declares has the line its name is written on, or else the first line of the macro call.
//	stderr: summary, resolved sites after adding each config, unresolved sites per reason and the five cfg conditions that disabled the most,
//	    unread files per reason, workspaces that could not be loaded.
//
// All paths are relative to the repository folder, and the repository folder itself is ".". Lines count only line feeds.
//
// The contract for counting call sites. The Rust rule file must record the same sites with the same keys as this contract.
//
//  1. A call expression (CallExpr) whose callee, with parentheses stripped, is a path is one site.
//     With a single segment and no leading `::` (f(), f::<T>()) x=1; longer (m::f(), T::f(), Self::f(), <T as Tr>::f()) x=0.
//     A method call expression (a.f()) is also one site, with x=0.
//  2. The key is the file, the line where the path's last name is written, that name, and x. Not the line where the call expression starts. A leading r# is dropped from the name.
//     Several calls with the same key on one line merge into one line listing every declaration. If any resolved, r=true.
//  3. Tuple structs and enum variants written like calls (Point(1, 2), Kind::Round(x), Self(x)) are sites and point at that struct or variant.
//     The name of Self(x) is Self. A struct literal S { .. } is not a site.
//  4. A macro call m!(..) is not a site. Calls written inside macro arguments are sites (m=1).
//     - If the analyzer expanded the macro without errors, the expansion decides. Only call expressions in the expansion whose name token is written in the file are sites.
//       Calls made by the macro definition or by built-in macros are not written in the file, so they are not sites.
//       Things written in the arguments that are not call expressions in the expansion (patterns, stringify! arguments) are not sites either.
//     - If the analyzer could not find the macro or failed to expand it, sites are found from the argument tokens and written with r=false.
//       A name token directly followed by a parenthesized group is one site. If the name is preceded by a single `.` or `::`, x=0; otherwise x=1.
//       If the name is preceded by fn, struct, macro, `#` or `$`, it is not a site. Bracket groups after `#` (attributes) are not entered.
//       These sites are estimates, since patterns and types cannot be told apart. Sites found in the expansion stay even if there was an error.
//     - The definition bodies of macro_rules! and macro are not walked.
//     - Calls in a file pulled in with include! are sites of that file. Calls in items with attribute macros (#[test] and the like) are ordinary sites (no m).
//  5. Calls not written as calls, such as operators, `?`, indexing, dereference and drop, are not sites.
//     If the callee is not a path it is not a site: closures called in place ((|x| x)(1)), functions held in fields ((s.f)(1)), calls of a call's result (the outer one in f()()).
//  6. Calls of local variables, parameters, consts and statics holding closures or function pointers are sites and record that variable (same as rule 5 of the Go contract).
//     What they hold is not followed.
//  7. The declaration is whatever the analyzer chose.
//     - If the receiver type is known, it is that type's method or associated function. A trait method called on a concrete type records the function inside that type's impl.
//       If the impl does not restate the method (the trait's default implementation), the method written in the trait is recorded.
//     - Calls through generic bounds (T: Tr) or dyn Tr record the method written in the trait. Implementing types are not followed.
//     - Methods generated by built-in derives (Clone, Default and the like) record the position of that derive attribute with kind Derive. They are not definitions.
//     - Declarations generated by macros record the line where the name is written in the file, or else the first line of the macro call.
//       If the name is written inside a macro call's arguments or not written in the file, (macro) is appended to the kind.
//  8. Declarations outside the repository (standard library, downloaded crates) are not written (r=true, o=true). Workspace crates and in-repository path dependencies are inside.
//  9. If the analyzer could not resolve it, r=false and the reason (u) is written. With several reasons, the first in the order below excluding cfg is written.
//     cfg           the site is inside an item or file not enabled in any analyzed config. The analyzer does not look at disabled code.
//     proc-macro    procedural macros are not run: the site is in a function-like procedural macro's arguments, in an item with a procedural macro attribute,
//                   or the receiver (or path prefix) type carries an unexpanded derive or procedural macro attribute.
//     macro         in the arguments of some other macro the analyzer could not find or failed to expand.
//     build-script  none of the above, and the site's crate include!s a file from OUT_DIR. Build scripts are not run, so that file does not exist.
//                   Decided per crate, so this is an upper bound.
//     other         anything else.
//     Calls chained on the value returned by an unresolved call (g in a.f().g(), g in let x = a.f(); x.g()) are unresolved because the receiver type is unknown.
//     Such sites trace the value back and inherit the reason of the first unresolved call. Tracing back stays within the function.
//
// Kinds: Func (free function), Method (in an impl, with self), AssocFunc (in an impl, without self), TraitMethod (function written in a trait),
// Struct, Variant, Local (local variables and parameters), Const, Static, Derive. Enum, Union, Trait, TypeAlias and Macro also exist, for uses pointing at things that cannot be called.
// "Is a definition" (d[4]) follows calls-truth.mjs: functions (including trait methods without bodies), structs and variants are definitions.
// Variables, consts and statics are definitions only when they hold a closure directly (let f = |x| x;). Parameters and Derive are not.
// A const or static at module level has d[7]=1.
// The first line of a declaration is the line of the first token excluding attributes and doc comments; the last line is the line of the last token.
// For declarations generated by macros, if both the first and last tokens are written in the file, those lines are recorded; otherwise the lines the macro call spans.
//
// Import shape. The spec of `mod name;` is "mod name" and target is that module's file. Inline mods with bodies are not recorded.
// A use has one line per leaf, and spec is the path to the leaf (use a::{b, c::*} gives a::b and a::c::*). Names renamed with `as` are not in spec, and {self} is the preceding path.
// target is the file declaring that name. Re-exports (pub use) are followed to the declaring file; modules and `*` record the file defining that module (or enum).
// If one name points at different files as a type, value and macro, there is one line per target.
//
// Several configs are analyzed and the answers merged. The analyzer does not look at code disabled by cfg, so one config cannot resolve sites inside it.
// Configs are separated by spaces, and one config by commas: target name (this machine's if absent), test (enables cfg(test)),
// all-features (enables all cargo features; otherwise the default features), cfg=name (enables that cfg). debug_assertions is always on.
// The default configs are in measure/truth-rust.sh.
//   - A site is r=true if it resolved in any config, and every declaration found in any config is recorded.
//     calls-compare.mjs counts the engine as right when all its chosen declarations are among the truth's, so a declaration that differs by config is right either way.
//   - A file is read if it was read in any config, and off is the number of items disabled in every config that read the file.
//   - Sites estimated from tokens (contract 4) are dropped if another config expanded that macro without errors. The expansion decides.
// Each workspace (Cargo.toml) is loaded separately. Cargo.toml files of packages in an already loaded workspace are not loaded again.
// tests/, benches/, examples/ and build.rs are each read as one crate when cargo lists them as targets. Build scripts are only read too.
// If a file is in several crates, the answer of the crate the analyzer lists first is used; if in several workspaces, the one loaded first.
// Files pointed at by a mod disabled by cfg are recorded with why="cfg", and calls in them as sites with u="cfg". Items disabled within a file count in off.
// Files no mod points at (test data, unused generated files) have why="not in module tree" and no sites are recorded.
// Symlinked folders pointing inside the repository are not entered, and files the analyzer read through a link are recorded by their real path.
// Generated code in the repository is read like any file if reached by mod or include!.
//
// The repository's code is only read. Build scripts are not run and no procedural macro server is started.
// cargo is called only to get the package and target lists (measure/truth-rust.sh records and enforces which commands were called).
// The repository's .cargo/config.toml is not read. The --cfg flags and environment variables it gives are not part of the analysis.
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use either::Either;
use hir::{
    Adt, AsAssocItem, AssocItemContainer, CallableKind, CfgAtom, CfgExpr, CfgOptions, Crate, HasSource, HirFileId, InFile,
    Local, ModuleDef, PathResolution, Semantics, Symbol,
};
use ide_db::{
    RootDatabase,
    base_db::{SourceDatabase, TargetKind},
};
use load_cargo::{LoadCargoConfig, ProcMacroServerChoice, load_workspace};
use paths::AbsPathBuf;
use project_model::{
    CargoConfig, CargoFeatures, CfgOverrides, ProjectManifest, ProjectWorkspace, ProjectWorkspaceKind, RustLibSource,
};
use syntax::{
    AstNode, Edition, NodeOrToken, SourceFile, SyntaxKind, SyntaxNode, SyntaxToken, T, TextSize,
    ast::{self, HasAttrs, HasName},
    match_ast,
};
use vfs::{FileId, Vfs};

// [file, line, name, kind, is a definition, first line of the declaration, last line, is a module-level value]. Comparing in this order sorts by file, line, name.
type Decl = (String, u32, String, String, bool, u32, u32, u8);

// Reasons for not resolving. When several meet on one key, the earlier one is written. cfg remains only on sites not enabled in any config.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Cause {
    ProcMacro,
    Macro,
    BuildScript,
    Other,
    Cfg,
}

impl Cause {
    fn name(self) -> &'static str {
        match self {
            Cause::Cfg => "cfg",
            Cause::ProcMacro => "proc-macro",
            Cause::Macro => "macro",
            Cause::BuildScript => "build-script",
            Cause::Other => "other",
        }
    }
}

enum Found {
    Inside(Decl),
    Outside,
    No(Cause),
}

#[derive(Default)]
struct Site {
    resolved: bool,
    outside: bool,
    decls: BTreeSet<Decl>,
    in_macro: bool,
    cause: Option<Cause>,
    pred: Option<u32>,  // cfg condition that disabled this site (index into Truth.preds)
    guess: Option<u32>, // if the site was only estimated from macro argument tokens, the position of that macro call's `!`
}

#[derive(Default)]
struct Link {
    resolved: bool,
    targets: BTreeSet<String>,
    in_macro: bool,
    cause: Option<Cause>,
}

// The crate that read a file: target name, target kind, the crate's root file. walked counts how often this file was read enabled.
#[derive(Clone)]
struct Owner {
    name: String,
    kind: &'static str,
    root: String,
    why: &'static str,
    walked: u32,
}

// One config to analyze: target (this machine's if absent), whether test is on, whether all cargo features are on, extra cfg names to enable.
struct Config {
    name: String,
    target: Option<String>,
    test: bool,
    all_features: bool,
    flags: Vec<String>,
}

struct Truth {
    root: AbsPathBuf,
    symlinks: Vec<(String, Option<String>)>, // links in the repository: link path → real path it points at (None if outside the repository)
    round: usize,                       // index of the config being analyzed
    seen: HashSet<String>,              // files already walked in this config
    preds: Vec<String>,                 // cfg conditions that disabled items
    off: BTreeMap<(String, u32), u32>,  // items disabled by cfg: (file, position of the last token) → times disabled
    expanded: HashSet<(String, u32)>,   // macro calls expanded without errors: (file, position of `!`)
    manifests: BTreeSet<String>,        // folders with a Cargo.toml
    disk: Vec<String>,                  // .rs files on disk
    failed: BTreeMap<String, String>,   // folder of a Cargo.toml that could not be loaded → error
    bare: BTreeMap<String, String>,     // folder of a Cargo.toml loaded without dependency crates → error
    covered: HashSet<String>,           // folders of packages in loaded workspaces
    sites: BTreeMap<(String, u32, String, u8), Site>,
    // Places a named field is named: (file, line, name, is a key) → declarations in the repository, and whether one is outside it.
    fields: BTreeMap<(String, u32, String, bool), (BTreeSet<(String, u32)>, bool)>,
    links: BTreeMap<(String, String), Link>,
    owners: BTreeMap<String, Owner>,
    out_dir: HashSet<String>, // crates (root files) that could not include! files from OUT_DIR
    exprs: usize,             // call expressions in files read
    workspaces: usize,
    crates: usize,
    std: String, // how the standard library was loaded
}

// Where the tree being walked came from. Disk is a file the analyzer did not read, read straight from disk.
#[derive(Clone, Copy)]
enum Src {
    Db(HirFileId),
    Disk,
}

// One file read straight from disk: path, line start offsets, whether it uses its own folder to find child mods (mod.rs, root, #[path]).
struct Here {
    rel: String,
    path: PathBuf,
    starts: Vec<u32>,
    mod_rs: bool,
}

struct Walk<'a, 'db> {
    t: &'a mut Truth,
    db: &'db RootDatabase,
    vfs: &'a Vfs,
    sema: Semantics<'db, RootDatabase>,
    live: &'a BTreeMap<String, FileId>, // files in the module tree of this workspace
    cfg: &'db CfgOptions,
    owner: Owner,
    here: Here,
    pred: u32,          // cfg condition that disabled where we are walking
    guess: Option<u32>, // while estimating sites from macro argument tokens, the position of that macro call's `!`
    starts: HashMap<FileId, Vec<u32>>,
}

fn line_starts(text: &str) -> Vec<u32> {
    std::iter::once(0).chain(text.match_indices('\n').map(|(at, _)| at as u32 + 1)).collect()
}

fn line_at(starts: &[u32], at: TextSize) -> u32 {
    starts.partition_point(|&start| start <= u32::from(at)) as u32
}

// Whether a token is written inside a macro call's arguments.
fn in_macro_args(token: &SyntaxToken) -> bool {
    token.parent_ancestors().any(|it| {
        it.kind() == SyntaxKind::TOKEN_TREE && it.parent().is_some_and(|up| up.kind() == SyntaxKind::MACRO_CALL)
    })
}

impl Truth {
    // Repository-relative path of a file the analyzer read. None if outside the repository.
    // Paths through linked folders become the real file's path, because the on-disk file list counts only real files.
    fn rel(&self, vfs: &Vfs, file: FileId) -> Option<String> {
        let path = vfs.file_path(file).as_path()?.strip_prefix(&self.root)?.as_str();
        for (link, real) in &self.symlinks {
            if let Some(rest) = path.strip_prefix(link.as_str())
                && (rest.is_empty() || rest.starts_with('/'))
            {
                return Some(format!("{}{rest}", real.as_ref()?).trim_start_matches('/').to_owned());
            }
        }
        Some(path.to_owned())
    }
}

fn plain(name: &str) -> String {
    name.trim_start_matches("r#").to_owned()
}

impl<'db> Walk<'_, 'db> {
    fn rel(&self, file: FileId) -> Option<String> {
        self.t.rel(self.vfs, file)
    }

    fn line(&mut self, file: FileId, at: TextSize) -> u32 {
        let db = self.db;
        line_at(self.starts.entry(file).or_insert_with(|| line_starts(db.file_text(file).text(db))), at)
    }

    // Where a token is written in the file. Tokens of a macro expansion have a position only if the caller wrote them in the file.
    fn written(&self, file: HirFileId, token: &SyntaxToken) -> Option<(FileId, TextSize)> {
        match file {
            HirFileId::FileId(it) => Some((it.file_id(self.db), token.text_range().start())),
            HirFileId::MacroFile(_) => {
                let range = InFile::new(file, token.clone()).original_file_range_opt(self.db)?;
                let id = range.file_id.file_id(self.db);
                // Tokens made by built-in macros take the whole macro call as their range. Only a token with the same text is a written one.
                let text = self.db.file_text(id).text(self.db);
                let (start, end) = (usize::from(range.range.start()), usize::from(range.range.end()));
                (text.get(start..end) == Some(token.text())).then_some((id, range.range.start()))
            }
        }
    }

    // Whether that written position is inside a macro call's arguments.
    fn in_macro(&self, file: HirFileId, token: &SyntaxToken, id: FileId, at: TextSize) -> bool {
        match file {
            HirFileId::FileId(_) => in_macro_args(token),
            HirFileId::MacroFile(_) => {
                let tree = self.sema.parse_guess_edition(id);
                tree.syntax().token_at_offset(at).right_biased().is_some_and(|it| in_macro_args(&it))
            }
        }
    }

    // The in-repository file and position where a token is written. None if the token is not written in a file or is outside the repository.
    fn spot(&self, src: Src, token: &SyntaxToken) -> Option<(String, TextSize, Option<FileId>)> {
        match src {
            Src::Disk => Some((self.here.rel.clone(), token.text_range().start(), None)),
            Src::Db(file) => {
                let (id, at) = self.written(file, token)?;
                Some((self.rel(id)?, at, Some(id)))
            }
        }
    }

    // The key's file and line, and whether it is inside a macro call's arguments.
    fn place(&mut self, src: Src, token: &SyntaxToken) -> Option<(String, u32, bool)> {
        let (rel, at, id) = self.spot(src, token)?;
        Some(match (src, id) {
            (Src::Db(file), Some(id)) => (rel, self.line(id, at), self.in_macro(file, token, id, at)),
            _ => (rel, line_at(&self.here.starts, at), in_macro_args(token)),
        })
    }

    fn site(&mut self, src: Src, token: &SyntaxToken, x: u8, find: impl FnOnce(&mut Self) -> Found) {
        let Some((file, line, in_macro)) = self.place(src, token) else { return };
        let found = find(self);
        let (pred, guess) = (self.pred, self.guess);
        let key = (file, line, plain(token.text()), x);
        let fresh = !self.t.sites.contains_key(&key);
        let site = self.t.sites.entry(key).or_default();
        // A site seen even once in an expansion or syntax tree is not an estimate.
        if guess.is_none() || fresh {
            site.guess = guess;
        }
        site.in_macro |= in_macro;
        if matches!(found, Found::No(Cause::Cfg)) {
            site.pred.get_or_insert(pred);
        }
        match found {
            Found::Inside(decl) => {
                site.resolved = true;
                site.decls.insert(decl);
            }
            Found::Outside => {
                site.resolved = true;
                site.outside = true;
            }
            Found::No(cause) => site.cause = Some(site.cause.map_or(cause, |it| it.min(cause))),
        }
    }

    // One place a named field is named. `find` gives the field the analyzer resolved it to; it is not asked about code that is off.
    fn field(&mut self, src: Src, token: Option<SyntaxToken>, key: bool, find: impl FnOnce(&Self) -> Option<hir::Field>, off: bool) {
        let Some(token) = token.filter(|it| it.kind() == SyntaxKind::IDENT) else { return };
        let Some((file, at, _)) = self.spot(src, &token) else { return };
        let Some((_, line, _)) = self.place(src, &token) else { return };
        let declared = if off { None } else { find(self).and_then(|it| self.declared(it)) };
        // What a macro makes of a declaration names the field with the declaration's own name: that is no other place.
        if matches!(&declared, Some(Some((of, _, name))) if *of == file && *name == Some(at)) {
            return;
        }
        let row = self.t.fields.entry((file, line, plain(token.text()), key)).or_default();
        match declared {
            Some(Some((file, line, _))) => drop(row.0.insert((file, line))),
            Some(None) => row.1 = true,
            None => {}
        }
    }

    // Where a field is declared: file and line of its name, and where the name is written if the file writes it.
    // Outer None for a field without a name; inner None means outside the repository.
    fn declared(&mut self, field: hir::Field) -> Option<Option<(String, u32, Option<TextSize>)>> {
        let db = self.db;
        let found = field.source(db)?;
        let hir::FieldSource::Named(node) = &found.value else { return None };
        if self.rel(found.file_id.original_file(db).file_id(db)).is_none() {
            return Some(None);
        }
        let token = node.name()?.syntax().first_token()?;
        let written = self.written(found.file_id, &token);
        let (id, at) = written.unwrap_or_else(|| {
            let range = InFile::new(found.file_id, node.syntax().text_range()).original_node_file_range_with_macro_call_input(db);
            (range.file_id.file_id(db), range.range.start())
        });
        let Some(rel) = self.rel(id) else { return Some(None) };
        Some(Some((rel, self.line(id, at), written.map(|(_, at)| at))))
    }

    // One import line. Outer None for target means unresolved; inner empty means outside the repository.
    fn link(&mut self, src: Src, token: &SyntaxToken, spec: String, target: Option<BTreeSet<String>>, off: bool) {
        let Some((file, _, in_macro)) = self.place(src, token) else { return };
        let link = self.t.links.entry((file, spec)).or_default();
        link.in_macro |= in_macro;
        match target {
            Some(files) => {
                link.resolved = true;
                link.targets.extend(files);
            }
            None => {
                let cause = if off { Cause::Cfg } else { Cause::Other };
                link.cause = Some(link.cause.map_or(cause, |it| it.min(cause)));
            }
        }
    }

    // The cfg condition attached to a node that is false in the current config. None means the node is enabled.
    fn cfg_off(&self, node: &SyntaxNode) -> Option<String> {
        // ponytail: cfg wrapped in cfg_attr is not looked at. If such items show up in measurements, resolve cfg_attr first.
        node.children().filter_map(ast::Attr::cast).find_map(|attr| match attr.meta()? {
            ast::Meta::CfgMeta(meta) => {
                let predicate = meta.cfg_predicate()?;
                let text = predicate.syntax().text().to_string().split_whitespace().collect::<String>();
                (self.cfg.check(&CfgExpr::parse_from_ast(predicate)) == Some(false)).then_some(text)
            }
            _ => None,
        })
    }

    // Remember the condition that disabled where we walk from here on.
    fn blame(&mut self, pred: String) {
        let known = self.t.preds.iter().position(|it| *it == pred);
        self.pred = known.unwrap_or_else(|| {
            self.t.preds.push(pred);
            self.t.preds.len() - 1
        }) as u32;
    }

    fn walk(&mut self, src: Src, node: &SyntaxNode, off: bool) {
        for child in node.children() {
            let mut off = off;
            if !off && let Some(pred) = self.cfg_off(&child) {
                off = true;
                self.blame(pred);
                // Count disabled items per position. When several configs are analyzed, only items disabled in every config go into the file list's off.
                if let Some((file, at, _)) = child.last_token().and_then(|it| self.spot(src, &it)) {
                    *self.t.off.entry((file, at.into())).or_default() += 1;
                }
            }
            match child.kind() {
                SyntaxKind::CALL_EXPR => self.call(src, ast::CallExpr::cast(child.clone()).unwrap(), off),
                SyntaxKind::METHOD_CALL_EXPR => self.method(src, ast::MethodCallExpr::cast(child.clone()).unwrap(), off),
                SyntaxKind::FIELD_EXPR => {
                    let node = ast::FieldExpr::cast(child.clone()).unwrap();
                    let token = node.name_ref().and_then(|it| it.syntax().first_token());
                    self.field(src, token, false, |walk| walk.sema.resolve_field(&node)?.left(), off);
                }
                SyntaxKind::RECORD_EXPR_FIELD => {
                    let node = ast::RecordExprField::cast(child.clone()).unwrap();
                    let token = node.field_name().and_then(|it| it.syntax().first_token());
                    self.field(src, token, true, |walk| Some(walk.sema.resolve_record_field(&node)?.0), off);
                }
                SyntaxKind::RECORD_PAT_FIELD => {
                    let node = ast::RecordPatField::cast(child.clone()).unwrap();
                    let token = node.field_name().and_then(|it| match it {
                        ast::NameOrNameRef::Name(it) => it.syntax().first_token(),
                        ast::NameOrNameRef::NameRef(it) => it.syntax().first_token(),
                    });
                    self.field(src, token, true, |walk| Some(walk.sema.resolve_record_pat_field(&node)?.0), off);
                }
                SyntaxKind::MACRO_CALL => {
                    self.macro_call(src, ast::MacroCall::cast(child).unwrap(), off);
                    continue;
                }
                SyntaxKind::MACRO_RULES | SyntaxKind::MACRO_DEF => continue,
                SyntaxKind::USE => {
                    if let Some(tree) = ast::Use::cast(child).unwrap().use_tree() {
                        self.use_tree(src, &tree, "", off);
                    }
                    continue;
                }
                SyntaxKind::MODULE => self.module(src, ast::Module::cast(child.clone()).unwrap(), off),
                _ => {}
            }
            // Items with attribute macros are read from the analyzer's expansion. Built-in attributes (#[test]) work that way.
            if !off
                && let Some(item) = ast::Item::cast(child.clone())
                && let Some(expanded) = self.sema.expand_attr_macro(&item)
            {
                self.walk(Src::Db(expanded.value.file_id), &expanded.value.value, false);
                continue;
            }
            self.walk(src, &child, off);
        }
    }

    fn call(&mut self, src: Src, call: ast::CallExpr, off: bool) {
        let Some(mut callee) = call.expr() else { return };
        while let ast::Expr::ParenExpr(inner) = &callee {
            let Some(inner) = inner.expr() else { return };
            callee = inner;
        }
        let ast::Expr::PathExpr(expr) = &callee else { return };
        let Some(path) = expr.path() else { return };
        let Some(segment) = path.segment() else { return };
        let Some(token) = segment.name_ref().and_then(|it| it.syntax().first_token()) else { return };
        let x = (path.qualifier().is_none() && segment.coloncolon_token().is_none()) as u8;
        self.site(src, &token, x, |walk| {
            if off {
                return Found::No(Cause::Cfg);
            }
            let found = match walk.sema.resolve_path(&path) {
                Some(PathResolution::Def(def)) => walk.decl(def),
                Some(PathResolution::Local(local)) => walk.local(local),
                // The path of Self(..) points at the impl. The callee's type tells which constructor it is.
                Some(PathResolution::SelfType(_)) => match walk.sema.resolve_expr_as_callable(&callee).map(|it| it.kind()) {
                    Some(CallableKind::TupleStruct(it)) => walk.decl(ModuleDef::Adt(Adt::Struct(it))),
                    Some(CallableKind::TupleEnumVariant(it)) => walk.decl(ModuleDef::EnumVariant(it)),
                    _ => None,
                },
                _ => None,
            };
            match found {
                Some(Some(decl)) => Found::Inside(decl),
                Some(None) => Found::Outside,
                None => Found::No(walk.path_why(&path)),
            }
        });
    }

    fn method(&mut self, src: Src, call: ast::MethodCallExpr, off: bool) {
        let Some(token) = call.name_ref().and_then(|it| it.syntax().first_token()) else { return };
        self.site(src, &token, 0, |walk| {
            if off {
                return Found::No(Cause::Cfg);
            }
            match walk.sema.resolve_method_call(&call).and_then(|it| walk.decl(ModuleDef::Function(it))) {
                Some(Some(decl)) => Found::Inside(decl),
                Some(None) => Found::Outside,
                None => Found::No(walk.method_why(&call, 12)),
            }
        });
    }

    // Whether the reason for not resolving is unrun procedural macros: checks whether the receiver (or path prefix) type or the enclosing item has a procedural macro.
    fn why(&self, node: &SyntaxNode, adt: Option<Adt>) -> Cause {
        let derived = adt.and_then(|it| self.sema.source(it)).is_some_and(|it| self.proc_attr(it.value.syntax()));
        if derived || node.ancestors().any(|it| self.proc_attr(&it)) { Cause::ProcMacro } else { Cause::Other }
    }

    // Reason a path was not resolved. If the path prefix is a type, look at that type.
    fn path_why(&self, path: &ast::Path) -> Cause {
        let adt = path.qualifier().and_then(|it| match self.sema.resolve_path(&it)? {
            PathResolution::Def(ModuleDef::Adt(it)) => Some(it),
            PathResolution::SelfType(it) => it.self_ty(self.db).as_adt(),
            _ => None,
        });
        self.why(path.syntax(), adt)
    }

    // Reason a method call was not resolved. If the receiver type is known, look at it; otherwise trace the receiver expression back.
    fn method_why(&self, call: &ast::MethodCallExpr, depth: u32) -> Cause {
        let receiver = call.receiver();
        let known = receiver.as_ref().and_then(|it| self.sema.type_of_expr(it));
        match self.why(call.syntax(), known.and_then(|it| it.original.strip_references().as_adt())) {
            Cause::Other => receiver.and_then(|it| self.trace(&it, depth)).unwrap_or(Cause::Other),
            cause => cause,
        }
    }

    // Reason the first call that made an expression's type unknown was not resolved. Traces back through method chains, fields, and expressions that gave a local variable its value.
    // So that sites left unresolved because an earlier call was unresolved are counted with that earlier call's reason.
    fn trace(&self, expr: &ast::Expr, depth: u32) -> Option<Cause> {
        if depth == 0 {
            return None;
        }
        let up = |it: Option<ast::Expr>| it.and_then(|it| self.trace(&it, depth - 1));
        match expr {
            ast::Expr::MethodCallExpr(it) => match self.sema.resolve_method_call(it) {
                None => Some(self.method_why(it, depth - 1)),
                Some(_) => up(it.receiver()),
            },
            ast::Expr::CallExpr(it) => {
                let ast::Expr::PathExpr(callee) = it.expr()? else { return None };
                let path = callee.path()?;
                self.sema.resolve_path(&path).is_none().then(|| self.path_why(&path))
            }
            ast::Expr::PathExpr(it) => {
                let PathResolution::Local(local) = self.sema.resolve_path(&it.path()?)? else { return None };
                let found = local.primary_source(self.db).source;
                let Either::Left(pattern) = found.value else { return None };
                // Find the same pattern again in a tree this Semantics knows. Nodes of another tree cannot be queried.
                let root = self.sema.parse_or_expand(found.file_id);
                let pattern = root.covering_element(pattern.syntax().text_range());
                up(pattern.ancestors().find_map(given).flatten())
            }
            ast::Expr::MacroExpr(it) => {
                let call = it.macro_call()?;
                let failed = self.sema.to_def(&call).is_none_or(|id| self.sema.expand(id).err.is_some());
                let proc = self.sema.resolve_macro_call(&call).is_some_and(|it| it.is_proc_macro());
                failed.then_some(if proc { Cause::ProcMacro } else { Cause::Macro })
            }
            ast::Expr::FieldExpr(it) => up(it.expr()),
            ast::Expr::AwaitExpr(it) => up(it.expr()),
            ast::Expr::TryExpr(it) => up(it.expr()),
            ast::Expr::ParenExpr(it) => up(it.expr()),
            ast::Expr::RefExpr(it) => up(it.expr()),
            ast::Expr::PrefixExpr(it) => up(it.expr()),
            ast::Expr::IndexExpr(it) => up(it.base()),
            _ => None,
        }
    }

    // Whether a node's attributes include a procedural macro (an unexpanded derive or an attribute macro).
    fn proc_attr(&self, node: &SyntaxNode) -> bool {
        let is_proc = |path: Option<ast::Path>| {
            matches!(
                path.and_then(|it| self.sema.resolve_path(&it)),
                Some(PathResolution::Def(ModuleDef::Macro(it))) if it.is_proc_macro()
            )
        };
        node.children().filter_map(ast::Attr::cast).filter_map(|it| it.meta()).any(|meta| match &meta {
            ast::Meta::TokenTreeMeta(it) if it.path().is_some_and(|it| it.syntax().text() == "derive") => self
                .sema
                .resolve_derive_macro(&meta)
                .is_some_and(|all| all.iter().any(|it| it.is_none_or(|it| it.is_proc_macro()))),
            ast::Meta::TokenTreeMeta(it) => is_proc(it.path()),
            ast::Meta::PathMeta(it) => is_proc(it.path()),
            _ => false,
        })
    }

    fn macro_call(&mut self, src: Src, call: ast::MacroCall, off: bool) {
        let Some(args) = call.token_tree() else { return };
        let mark = call.excl_token().and_then(|it| self.spot(src, &it)).map(|(file, at, _)| (file, u32::from(at)));
        if off {
            self.guess = mark.as_ref().map(|it| it.1);
            self.tokens(src, args.syntax(), Cause::Cfg);
            self.guess = None;
            return;
        }
        let name = call.path().and_then(|it| it.segment()).and_then(|it| it.name_ref()).map(|it| plain(it.text()));
        let name = name.unwrap_or_default();
        let expanded = self.sema.to_def(&call).map(|id| (id, self.sema.expand(id)));
        if let Some((id, expanded)) = &expanded {
            let file = HirFileId::from(*id);
            self.walk(Src::Db(file), &expanded.value, false);
            // A file pulled in with include! is a file this crate read.
            if name == "include"
                && let Some(token) = expanded.value.first_token()
                && let Some(rel) = self.written(file, &token).and_then(|(id, _)| self.rel(id))
            {
                let owner = Owner { why: "", walked: 1, ..self.owner.clone() };
                self.t.owners.entry(rel).and_modify(|it| it.walked += 1).or_insert(owner);
            }
        }
        if expanded.is_none_or(|(_, it)| it.err.is_some()) {
            if name.starts_with("include") && args.syntax().text().to_string().contains("OUT_DIR") {
                self.t.out_dir.insert(self.owner.root.clone());
            }
            let proc = self.sema.resolve_macro_call(&call).is_some_and(|it| it.is_proc_macro());
            self.guess = mark.as_ref().map(|it| it.1);
            self.tokens(src, args.syntax(), if proc { Cause::ProcMacro } else { Cause::Macro });
            self.guess = None;
        } else if let Some(mark) = mark {
            self.t.expanded.insert(mark);
        }
    }

    // Arguments of an unexpanded macro: a name followed by a parenthesized group is recorded as an unresolved site (contract 4).
    fn tokens(&mut self, src: Src, tree: &SyntaxNode, cause: Cause) {
        let mut before = [SyntaxKind::EOF; 2]; // the two previous meaningful tokens
        let mut name: Option<(SyntaxToken, [SyntaxKind; 2])> = None;
        for element in tree.children_with_tokens() {
            match element {
                NodeOrToken::Token(token) if token.kind().is_trivia() => {}
                NodeOrToken::Token(token) => {
                    name = (token.kind() == SyntaxKind::IDENT).then(|| (token.clone(), before));
                    before = [before[1], token.kind()];
                }
                NodeOrToken::Node(inner) => {
                    let paren = inner.first_token().is_some_and(|it| it.kind() == T!['(']);
                    if let Some((token, [far, near])) = name.take()
                        && paren
                        && !matches!(near, T![fn] | T![struct] | T![macro] | T![#] | T![$])
                    {
                        let qualified = near == T![.] && far != T![.] || near == T![:] && far == T![:];
                        self.site(src, &token, !qualified as u8, |_| Found::No(cause));
                    }
                    if !(before[1] == T![#] || before == [T![#], T![!]]) {
                        self.tokens(src, &inner, cause);
                    }
                    before = [before[1], SyntaxKind::TOKEN_TREE];
                }
            }
        }
    }

    fn use_tree(&mut self, src: Src, tree: &ast::UseTree, prefix: &str, off: bool) {
        let own = tree.path().map(|it| it.syntax().text().to_string().split_whitespace().collect::<String>());
        let own = own.filter(|it| !(it == "self" && !prefix.is_empty()));
        let spec = match &own {
            Some(own) if prefix.is_empty() => own.clone(),
            Some(own) => format!("{prefix}::{own}"),
            None => prefix.to_owned(),
        };
        if let Some(list) = tree.use_tree_list() {
            for inner in list.use_trees() {
                self.use_tree(src, &inner, &spec, off);
            }
            return;
        }
        // The leaf's position is the `*` or the last name. Its full path is its own path; {self} and a pathless `*` take the enclosing path.
        let star = tree.star_token();
        let last = || tree.path()?.segment()?.name_ref()?.syntax().first_token();
        let Some(token) = star.clone().or_else(last) else { return };
        let spec = if star.is_some() { format!("{spec}::*") } else { spec };
        let outer = || tree.syntax().ancestors().skip(1).filter_map(ast::UseTree::cast).find_map(|it| it.path());
        let Some(path) = own.and_then(|_| tree.path()).or_else(outer) else { return };
        let target = if off { None } else { self.sema.resolve_path_per_ns(&path).and_then(|it| self.targets(it)) };
        self.link(src, &token, spec, target, off);
    }

    // Files of the declarations a use path points at. None if unresolved in every namespace.
    fn targets(&mut self, found: hir::PathResolutionPerNs<'db>) -> Option<BTreeSet<String>> {
        let db = self.db;
        let mut files = BTreeSet::new();
        let mut any = false;
        for found in [found.type_ns, found.value_ns, found.macro_ns].into_iter().flatten() {
            let file = match found {
                PathResolution::Def(ModuleDef::Module(it)) => {
                    Some(self.rel(it.definition_source_file_id(db).original_file(db).file_id(db)))
                }
                PathResolution::Def(ModuleDef::BuiltinType(_)) => Some(None),
                PathResolution::Def(def) => self.decl(def).map(|it| it.map(|it| it.0)),
                _ => None,
            };
            if let Some(file) = file {
                any = true;
                files.extend(file);
            }
        }
        any.then_some(files)
    }

    fn module(&mut self, src: Src, module: ast::Module, off: bool) {
        if module.item_list().is_some() {
            return;
        }
        let Some(name) = module.name() else { return };
        let Some(token) = name.syntax().first_token() else { return };
        let spec = format!("mod {}", plain(name.text()));
        if off {
            self.link(src, &token, spec, None, true);
            // The analyzer does not read files pointed at by disabled mods. If the mod is written in the file being walked, find that file on disk and walk it.
            // ponytail: a mod written inside macro arguments does not add the `mod a { .. }` enclosing that macro call to its path.
            // If that shape shows up in measurements, find the enclosing mod from the written position.
            if self.spot(src, &token).is_some_and(|it| it.0 == self.here.rel) {
                self.off_module(&module, &plain(name.text()));
            }
            return;
        }
        let db = self.db;
        let file = self.sema.to_def(&module).and_then(|it| it.as_source_file_id(db));
        let target = file.map(|it| self.rel(it.file_id(db)).into_iter().collect());
        self.link(src, &token, spec, target, false);
    }

    // Find the file a cfg-disabled `mod name;` points at and walk it by syntax only. Every call in it has u="cfg".
    fn off_module(&mut self, module: &ast::Module, name: &str) {
        let dir = self.here.path.parent().unwrap().to_path_buf();
        let mut base = if self.here.mod_rs { dir.clone() } else { dir.join(self.here.path.file_stem().unwrap()) };
        let inline: Vec<_> = module.syntax().ancestors().skip(1).filter_map(ast::Module::cast).collect();
        for outer in inline.iter().rev() {
            base.push(outer.name().map(|it| plain(it.text())).unwrap_or_default());
        }
        let moved = module.attrs().find_map(|it| match it.meta()? {
            ast::Meta::KeyValueMeta(it) if it.path()?.syntax().text() == "path" => match it.expr()? {
                ast::Expr::Literal(it) => Some(it.syntax().text().to_string().trim_matches('"').to_owned()),
                _ => None,
            },
            _ => None,
        });
        let candidates = match &moved {
            Some(moved) if inline.is_empty() => vec![dir.join(moved)],
            Some(moved) => vec![base.join(moved)],
            None => vec![base.join(format!("{name}.rs")), base.join(name).join("mod.rs")],
        };
        // If found through a linked folder, use the real file's path.
        let Some(path) = candidates.into_iter().find_map(|it| std::fs::canonicalize(it).ok().filter(|it| it.is_file())) else {
            return;
        };
        let Ok(inside) = path.strip_prefix(&self.t.root) else { return };
        let rel = inside.to_string_lossy().into_owned();
        if self.live.contains_key(&rel) || self.t.owners.contains_key(&rel) {
            return;
        }
        let Ok(text) = std::fs::read_to_string(&path) else { return };
        self.t.owners.insert(rel.clone(), Owner { why: "cfg", walked: 0, ..self.owner.clone() });
        let tree = SourceFile::parse(&text, Edition::CURRENT).tree();
        let mod_rs = moved.is_some() || path.file_name().is_some_and(|it| it == "mod.rs");
        let here = Here { rel, path, starts: line_starts(&text), mod_rs };
        let back = std::mem::replace(&mut self.here, here);
        self.walk(Src::Disk, tree.syntax(), true);
        self.here = back;
    }

    // One declaration. Outer None means it cannot be written as a declaration; inner None means outside the repository.
    fn decl(&mut self, def: ModuleDef) -> Option<Option<Decl>> {
        let db = self.db;
        match def {
            ModuleDef::Function(it) => {
                let kind = match it.as_assoc_item(db).map(|it| it.container(db)) {
                    Some(AssocItemContainer::Trait(_)) => "TraitMethod",
                    Some(AssocItemContainer::Impl(_)) if it.has_self_param(db) => "Method",
                    Some(AssocItemContainer::Impl(_)) => "AssocFunc",
                    None => "Func",
                };
                let found = it.source_with_range(db)?;
                let (range, node) = found.value;
                match node {
                    Some(node) => self.named(InFile::new(found.file_id, node), kind, true, 0),
                    // Methods generated by built-in derives have no source. The analyzer gives the position of the derive attribute.
                    None => {
                        let range = InFile::new(found.file_id, range).original_node_file_range_rooted(db);
                        let id = range.file_id.file_id(db);
                        let Some(rel) = self.rel(id) else { return Some(None) };
                        let first = self.line(id, range.range.start());
                        let last = self.line(id, range.range.end() - TextSize::from(1));
                        Some(Some((rel, first, it.name(db).as_str().to_owned(), "Derive".to_owned(), false, first, last, 0)))
                    }
                }
            }
            ModuleDef::Adt(Adt::Struct(it)) => self.named(it.source(db)?, "Struct", true, 0),
            ModuleDef::Adt(Adt::Enum(it)) => self.named(it.source(db)?, "Enum", false, 0),
            ModuleDef::Adt(Adt::Union(it)) => self.named(it.source(db)?, "Union", false, 0),
            ModuleDef::EnumVariant(it) => self.named(it.source(db)?, "Variant", true, 0),
            ModuleDef::Const(it) => self.value(it.source(db)?, "Const"),
            ModuleDef::Static(it) => self.value(it.source(db)?, "Static"),
            ModuleDef::Trait(it) => self.named(it.source(db)?, "Trait", false, 0),
            ModuleDef::TypeAlias(it) => self.named(it.source(db)?, "TypeAlias", false, 0),
            ModuleDef::Macro(it) => {
                let found = it.source(db)?;
                match found.value {
                    Either::Left(node) => self.named(InFile::new(found.file_id, node), "Macro", false, 0),
                    Either::Right(node) => self.named(InFile::new(found.file_id, node), "Macro", false, 0),
                }
            }
            ModuleDef::Module(_) | ModuleDef::BuiltinType(_) => None,
        }
    }

    fn named<N: AstNode + HasName>(&mut self, found: InFile<N>, kind: &str, defines: bool, top: u8) -> Option<Option<Decl>> {
        let name = found.value.name()?;
        self.item(found.file_id, found.value.syntax(), name, kind, defines, top)
    }

    // const and static: a definition only when holding a closure directly, and a module-level value when at module level.
    fn value<N: AstNode + HasName>(&mut self, found: InFile<N>, kind: &str) -> Option<Option<Decl>> {
        let node = found.value.syntax();
        let defines = matches!(node.children().find_map(ast::Expr::cast), Some(ast::Expr::ClosureExpr(_)));
        let top = node.parent().is_some_and(|up| {
            up.kind() == SyntaxKind::SOURCE_FILE
                || up.kind() == SyntaxKind::ITEM_LIST && up.parent().is_some_and(|it| it.kind() == SyntaxKind::MODULE)
        });
        self.named(found, kind, defines, top as u8)
    }

    fn local(&mut self, local: Local<'db>) -> Option<Option<Decl>> {
        let found = local.primary_source(self.db).source;
        let Either::Left(pattern) = found.value else { return None };
        let holds = |it: &ast::LetStmt| matches!(it.initializer(), Some(ast::Expr::ClosureExpr(_)));
        let closure = pattern.syntax().parent().and_then(ast::LetStmt::cast).filter(holds);
        let node = closure.as_ref().map_or(pattern.syntax(), |it| it.syntax());
        self.item(found.file_id, node, pattern.name()?, "Local", closure.is_some(), 0)
    }

    fn item(
        &mut self,
        file: HirFileId,
        node: &SyntaxNode,
        name: ast::Name,
        kind: &str,
        defines: bool,
        top: u8,
    ) -> Option<Option<Decl>> {
        let db = self.db;
        // If tracing a macro call back ends in a file outside the repository, the declaration is outside the repository.
        if self.rel(file.original_file(db).file_id(db)).is_none() {
            return Some(None);
        }
        // In this analyzer doc comments are not comment tokens but nodes alongside attributes (DOC_COMMENT).
        let skipped = |kind: SyntaxKind| {
            matches!(kind, SyntaxKind::ATTR | SyntaxKind::DOC_COMMENT | SyntaxKind::COMMENT | SyntaxKind::WHITESPACE)
        };
        let first = match node.children_with_tokens().find(|it| !skipped(it.kind()))? {
            NodeOrToken::Node(it) => it.first_token()?,
            NodeOrToken::Token(it) => it,
        };
        let last = node.last_token()?;
        let (id, low, high) = match (self.written(file, &first), self.written(file, &last)) {
            (Some((id, low)), Some((other, high))) if id == other => (id, low, high),
            _ => {
                let range = InFile::new(file, node.text_range()).original_node_file_range_with_macro_call_input(db);
                (range.file_id.file_id(db), range.range.start(), range.range.end() - TextSize::from(1))
            }
        };
        let Some(rel) = self.rel(id) else { return Some(None) };
        let token = name.syntax().first_token()?;
        let at = self.written(file, &token).filter(|(it, _)| *it == id).map(|(_, at)| at);
        let made = at.is_none_or(|at| self.in_macro(file, &token, id, at));
        let kind = if made { format!("{kind}(macro)") } else { kind.to_owned() };
        let line = self.line(id, at.unwrap_or(low));
        Some(Some((rel, line, plain(name.text()), kind, defines, self.line(id, low), self.line(id, high), top)))
    }
}

// If the node around a pattern gives that pattern its value, that expression: the initializer of let, the scrutinee of if let and match, the iterable of for,
// and for closure parameters, the receiver of the method call that took the closure. Outer None means keep going up.
fn given(node: SyntaxNode) -> Option<Option<ast::Expr>> {
    let fed = |it: ast::Param| {
        let closure = it.syntax().parent()?.parent().and_then(ast::ClosureExpr::cast)?;
        closure.syntax().parent()?.parent().and_then(ast::MethodCallExpr::cast)?.receiver()
    };
    match_ast! {
        match node {
            ast::LetStmt(it) => Some(it.initializer()),
            ast::LetExpr(it) => Some(it.expr()),
            ast::MatchArm(it) => Some(it.syntax().parent().and_then(|it| it.parent()).and_then(ast::MatchExpr::cast).and_then(|it| it.expr())),
            ast::ForExpr(it) => Some(it.iterable()),
            ast::Param(it) => Some(fed(it)),
            _ => None,
        }
    }
}

fn target_kind(kind: TargetKind) -> &'static str {
    match kind {
        TargetKind::Bin => "bin",
        TargetKind::Lib { is_proc_macro: true } => "proc-macro",
        TargetKind::Lib { is_proc_macro: false } => "lib",
        TargetKind::Example => "example",
        TargetKind::Test => "test",
        TargetKind::Bench => "bench",
        TargetKind::BuildScript => "custom-build",
        TargetKind::Other => "other",
    }
}

// Loads the workspace of one Cargo.toml and walks the files of in-repository crates.
fn workspace(t: &mut Truth, dir: &str, manifest: &Path, sysroot: &AbsPathBuf, config: &Config) -> Result<(), String> {
    let cargo_config = CargoConfig {
        target: config.target.clone(),
        features: if config.all_features { CargoFeatures::All } else { CargoFeatures::default() },
        sysroot: Some(RustLibSource::Path(sysroot.clone())),
        sysroot_src: Some(sysroot.join("lib/rustlib/src/rust/library")),
        cfg_overrides: CfgOverrides {
            global: cfg::CfgDiff::new(
                std::iter::once("debug_assertions")
                    .chain(config.flags.iter().map(String::as_str))
                    .map(|it| CfgAtom::Flag(Symbol::intern(it)))
                    .collect(),
                Vec::new(),
            ),
            selective: Default::default(),
        },
        set_test: config.test,
        ..CargoConfig::default()
    };
    // Build scripts are not run (load_out_dirs_from_check) and no procedural macro server is started.
    let load_config = LoadCargoConfig {
        load_out_dirs_from_check: false,
        with_proc_macro_server: ProcMacroServerChoice::None,
        prefill_caches: false,
        num_worker_threads: 1,
        proc_macro_processes: 1,
    };
    let manifest = ProjectManifest::from_manifest_file(AbsPathBuf::assert_utf8(manifest.to_path_buf()));
    let loaded = manifest.and_then(|it| ProjectWorkspace::load(it, &cargo_config, &|_| ()));
    let loaded = loaded.map_err(|it| it.root_cause().to_string())?;
    let ProjectWorkspaceKind::Cargo { cargo, error, .. } = &loaded.kind else {
        return Err("not a cargo workspace".to_owned());
    };
    // If dependency crates could not be fetched, the analyzer loads only the workspace's packages. That answer has many unresolved sites, so it goes in the summary.
    if let Some(error) = error {
        t.bare.insert(dir.to_owned(), format!("{error:#}").lines().next().unwrap_or_default().to_owned());
    }
    if loaded.sysroot.is_rust_lib_src_empty() {
        return Err(format!("could not load the standard library source: {sysroot}"));
    }
    // If cargo metadata cannot load it, the analyzer loads by folder structure only. Then the standard library's dependencies are estimates.
    t.std = match loaded.sysroot.metadata_error() {
        Some(error) => format!("loaded by folder structure ({})", error.lines().next().unwrap_or_default()),
        None => format!("{} packages", loaded.sysroot.num_packages()),
    };
    let mut targets = HashMap::new();
    for package in cargo.packages() {
        if let Some(dir) = cargo[package].manifest.parent().strip_prefix(&t.root) {
            t.covered.insert(if dir.as_str().is_empty() { ".".to_owned() } else { dir.as_str().to_owned() });
        }
        for &target in &cargo[package].targets {
            targets.insert(cargo[target].root.clone(), (cargo[target].name.clone(), target_kind(cargo[target].kind)));
        }
    }
    let (db, vfs, _) = load_workspace(loaded, &Default::default(), &load_config).map_err(|it| format!("{it:#}"))?;
    hir::attach_db(&db, || analyse(t, &db, &vfs, &targets));
    t.workspaces += (t.round == 0) as usize;
    Ok(())
}

fn analyse(t: &mut Truth, db: &RootDatabase, vfs: &Vfs, targets: &HashMap<AbsPathBuf, (String, &'static str)>) {
    let mut live = BTreeMap::new();
    for krate in Crate::all(db) {
        if !krate.origin(db).is_local() || t.rel(vfs, krate.root_file(db)).is_none() {
            continue;
        }
        t.crates += (t.round == 0) as usize;
        for module in krate.modules(db) {
            let Some(file) = module.as_source_file_id(db).map(|it| it.file_id(db)) else { continue };
            if let Some(rel) = t.rel(vfs, file) {
                live.entry(rel).or_insert(file);
            }
        }
    }
    for (rel_path, &file) in &live {
        // Within one config each file is walked once, by the workspace loaded first.
        if !t.seen.insert(rel_path.clone()) {
            continue;
        }
        // Made fresh per file. It holds on to expanded trees, so keeping it long grows memory.
        let sema = Semantics::new(db);
        let Some(module) = sema.file_to_module_def(file) else { continue };
        let krate = module.krate(db);
        let root = krate.root_file(db);
        let (name, kind) = match vfs.file_path(root).as_path().and_then(|it| targets.get(it)) {
            Some((name, kind)) => (name.clone(), *kind),
            None => (krate.display_name(db).map(|it| it.to_string()).unwrap_or_default(), "other"),
        };
        let edition_file = sema.attach_first_edition(file);
        let tree = sema.parse(edition_file);
        let calls = |it: &SyntaxNode| matches!(it.kind(), SyntaxKind::CALL_EXPR | SyntaxKind::METHOD_CALL_EXPR);
        let exprs = tree.syntax().descendants().filter(calls).count();
        let owner = Owner { name, kind, root: t.rel(vfs, root).unwrap_or_default(), why: "", walked: 1 };
        let path = PathBuf::from(t.root.as_str()).join(rel_path);
        let mod_rs = module.is_crate_root(db) || module.is_mod_rs(db);
        let here = Here { rel: rel_path.clone(), path, starts: Vec::new(), mod_rs };
        let cfg = krate.cfg(db);
        let seat = owner.clone();
        let starts = HashMap::new();
        let mut walk = Walk { t: &mut *t, db, vfs, sema, live: &live, cfg, owner: seat, here, pred: 0, guess: None, starts };
        // If #![cfg(..)] at the top of the file is false, the whole file is disabled.
        let off = walk.cfg_off(tree.syntax());
        if let Some(pred) = &off {
            walk.blame(pred.clone());
        }
        walk.walk(Src::Db(edition_file.into()), tree.syntax(), off.is_some());
        // A file read enabled in at least one config is a read file.
        match t.owners.get_mut(rel_path) {
            Some(old) if old.why.is_empty() => old.walked += off.is_none() as u32,
            _ if off.is_none() => {
                t.exprs += exprs;
                t.owners.insert(rel_path.clone(), owner);
            }
            Some(_) => {}
            None => {
                t.owners.insert(rel_path.clone(), Owner { why: "cfg", walked: 0, ..owner });
            }
        }
    }
}

// Finds the repository's .rs files and Cargo.toml files. Folders starting with a dot are not entered.
// Links are not followed; only where they point is noted. Files behind a link are counted once at their real place.
fn list(dir: &Path, root: &Path, t: &mut Truth, manifests: &mut Vec<String>) -> std::io::Result<()> {
    let mut entries = std::fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|it| it.file_name());
    for entry in entries {
        let (path, name) = (entry.path(), entry.file_name().to_string_lossy().into_owned());
        let rel = path.strip_prefix(root).unwrap().to_string_lossy().into_owned();
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            let real = std::fs::canonicalize(&path).ok();
            t.symlinks.push((rel, real.and_then(|it| Some(it.strip_prefix(root).ok()?.to_string_lossy().into_owned()))));
        } else if kind.is_dir() {
            if !name.starts_with('.') {
                list(&path, root, t, manifests)?;
            }
        } else if name == "Cargo.toml" {
            manifests.push(rel);
        } else if name.ends_with(".rs") {
            t.disk.push(rel);
        }
    }
    Ok(())
}

fn folder(file: &str) -> &str {
    file.rsplit_once('/').map_or(".", |(dir, _)| dir)
}

fn quote(text: &str) -> String {
    serde_json::to_string(text).unwrap()
}

fn run(repo: &str, prefix: &str, sysroot: &str, configs: &str) -> Result<(), String> {
    let io = |it: std::io::Error| it.to_string();
    let root = std::fs::canonicalize(repo).map_err(io)?;
    let sysroot = AbsPathBuf::assert_utf8(std::fs::canonicalize(sysroot).map_err(io)?);
    let configs: Vec<Config> = configs
        .split_whitespace()
        .map(|name| {
            let has = |word| name.split(',').any(|it| it == word);
            let flags = name.split(',').filter_map(|it| it.strip_prefix("cfg=")).map(str::to_owned).collect();
            let target = name.split(',').find(|it| !matches!(*it, "test" | "all-features") && !it.starts_with("cfg="));
            let (name, target) = (name.to_owned(), target.map(str::to_owned));
            Config { name, target, test: has("test"), all_features: has("all-features"), flags }
        })
        .collect();
    let mut t = Truth {
        root: AbsPathBuf::assert_utf8(root.clone()),
        symlinks: Vec::new(),
        round: 0,
        seen: HashSet::new(),
        preds: Vec::new(),
        off: BTreeMap::new(),
        expanded: HashSet::new(),
        manifests: BTreeSet::new(),
        disk: Vec::new(),
        failed: BTreeMap::new(),
        bare: BTreeMap::new(),
        covered: HashSet::new(),
        sites: BTreeMap::new(),
        fields: BTreeMap::new(),
        links: BTreeMap::new(),
        owners: BTreeMap::new(),
        out_dir: HashSet::new(),
        exprs: 0,
        workspaces: 0,
        crates: 0,
        std: String::new(),
    };
    let mut manifests = Vec::new();
    list(&root, &root, &mut t, &mut manifests).map_err(io)?;
    t.disk.sort();
    // Load Cargo.toml files in shallow folders first, so a workspace root comes before its members.
    manifests.sort_by_key(|it| (it.matches('/').count(), it.clone()));
    t.manifests = manifests.iter().map(|it| folder(it).to_owned()).collect();
    // Load the same workspaces again for each config and merge the answers. The Cargo.toml files to load are decided in the first config.
    let mut roots = Vec::new();
    let mut progress = Vec::new();
    for (round, config) in configs.iter().enumerate() {
        t.round = round;
        t.seen.clear();
        for manifest in &manifests {
            if if round == 0 { t.covered.contains(folder(manifest)) } else { !roots.contains(&manifest) } {
                continue;
            }
            if round == 0 {
                roots.push(manifest);
            }
            if let Err(error) = workspace(&mut t, folder(manifest), &root.join(manifest), &sysroot, config) {
                let first = error.lines().next().unwrap_or_default();
                t.failed.entry(folder(manifest).to_owned()).or_insert(format!("{}: {first}", config.name));
            }
        }
        progress.push(t.sites.values().filter(|it| it.resolved).count());
    }

    // Sites left without a reason in crates that could not include! files from OUT_DIR are attributed to build scripts.
    let built = |owners: &BTreeMap<String, Owner>, file: &str, cause: &mut Option<Cause>| {
        if *cause == Some(Cause::Other) && owners.get(file).is_some_and(|it| t.out_dir.contains(&it.root)) {
            *cause = Some(Cause::BuildScript);
        }
    };
    let (mut sites, mut inside, mut outside, mut unresolved) = (0, 0, 0, BTreeMap::<&str, usize>::new());
    let mut preds = vec![0usize; t.preds.len()];
    let mut rows = String::new();
    for ((file, line, name, x), site) in &mut t.sites {
        // Sites estimated from tokens are dropped if another config expanded that macro. They were not in the expansion (contract 4).
        if site.guess.is_some_and(|at| t.expanded.contains(&(file.clone(), at))) {
            continue;
        }
        sites += 1;
        built(&t.owners, file, &mut site.cause);
        let (f, n, r, o) = (quote(file), quote(name), site.resolved, site.outside);
        write!(rows, r#"{{"f":{f},"l":{line},"n":{n},"x":{x},"j":0,"r":{r},"o":{o},"d":["#).unwrap();
        for (i, (file, at, name, kind, defines, first, last, top)) in site.decls.iter().enumerate() {
            let (comma, file, name, kind) = (if i > 0 { "," } else { "" }, quote(file), quote(name), quote(kind));
            write!(rows, "{comma}[{file},{name},{at},{kind},{defines},{first},{last},{top}]").unwrap();
        }
        rows.push(']');
        if site.in_macro {
            rows.push_str(r#","m":1"#);
        }
        match site.cause.filter(|_| !site.resolved) {
            Some(cause) => {
                write!(rows, r#","u":"{}""#, cause.name()).unwrap();
                *unresolved.entry(cause.name()).or_default() += 1;
                if let Some(pred) = site.pred.filter(|_| cause == Cause::Cfg) {
                    preds[pred as usize] += 1;
                }
            }
            None if site.decls.is_empty() => outside += 1,
            None => inside += 1,
        }
        rows.push_str("}\n");
    }
    std::fs::write(format!("{prefix}.truth.jsonl"), rows).map_err(io)?;

    let mut rows = String::new();
    for ((file, line, name, key), (declared, outside)) in &t.fields {
        let (file, name, k) = (quote(file), quote(name), if *key { "key" } else { "use" });
        let d: Vec<String> = declared.iter().map(|(file, line)| format!("[{},{line}]", quote(file))).collect();
        writeln!(rows, r#"{{"file":{file},"line":{line},"name":{name},"k":"{k}","d":[{}],"o":{outside}}}"#, d.join(",")).unwrap();
    }
    std::fs::write(format!("{prefix}.fields.jsonl"), rows).map_err(io)?;
    let field_places = (t.fields.len(), t.fields.values().filter(|it| !it.0.is_empty()).count(), t.fields.values().filter(|it| it.0.is_empty() && !it.1).count());

    // The package folder a file belongs to: the folder of the nearest Cargo.toml.
    let project = |file: &str| {
        let mut dir = folder(file);
        loop {
            if t.manifests.contains(dir) {
                return Some(dir.to_owned());
            }
            if dir == "." {
                return None;
            }
            dir = folder(dir);
        }
    };
    let null = |it: Option<String>| it.map_or("null".to_owned(), |it| quote(&it));
    let (mut linked, mut unlinked) = (0, 0);
    let mut rows = String::new();
    for ((file, spec), link) in &mut t.links {
        built(&t.owners, file, &mut link.cause);
        let head = format!(r#"{{"project":{},"file":{},"spec":{}"#, null(project(file)), quote(file), quote(spec));
        let tail = match link.cause.filter(|_| !link.resolved) {
            Some(cause) => format!(r#","r":false,"u":"{}"}}"#, cause.name()),
            None => r#","r":true}"#.to_owned(),
        };
        let tail = if link.in_macro { tail.replacen(r#","r""#, r#","m":1,"r""#, 1) } else { tail };
        linked += !link.targets.is_empty() as usize;
        unlinked += !link.resolved as usize;
        if link.targets.is_empty() {
            writeln!(rows, r#"{head},"target":null{tail}"#).unwrap();
        }
        for target in &link.targets {
            writeln!(rows, r#"{head},"target":{}{tail}"#, quote(target)).unwrap();
        }
    }
    std::fs::write(format!("{prefix}.imports.jsonl"), rows).map_err(io)?;

    // Per file, the number of items disabled in every config that read that file enabled.
    let mut dead = HashMap::<&str, u32>::new();
    for ((file, _), times) in &t.off {
        if t.owners.get(file).is_some_and(|it| it.walked > 0 && *times >= it.walked) {
            *dead.entry(file).or_default() += 1;
        }
    }
    let mut skipped = BTreeMap::<&str, usize>::new();
    let mut read = 0;
    let mut rows = String::new();
    for file in &t.disk {
        let project = project(file);
        let owner = t.owners.get(file);
        let why = match (owner, &project) {
            (Some(owner), _) => owner.why,
            (None, None) => "no package",
            (None, Some(dir)) if t.failed.contains_key(dir) => "workspace error",
            (None, Some(_)) => "not in module tree",
        };
        if why.is_empty() {
            read += 1;
        } else {
            *skipped.entry(why).or_default() += 1;
        }
        let (krate, kind) = (null(owner.map(|it| it.name.clone())), null(owner.map(|it| it.kind.to_owned())));
        let off = dead.get(file.as_str()).copied().unwrap_or(0);
        let (project, file, why) = (null(project), quote(file), quote(why));
        writeln!(rows, r#"{{"project":{project},"file":{file},"crate":{krate},"target":{kind},"off":{off},"why":{why}}}"#)
            .unwrap();
    }
    std::fs::write(format!("{prefix}.files.jsonl"), rows).map_err(io)?;
    // Every file read must be in the on-disk file list. Otherwise the file-finding rule disagrees with the analyzer.
    if let Some(file) = t.owners.keys().find(|it| t.disk.binary_search(it).is_err()) {
        return Err(format!("a file read is not in the on-disk file list: {file}"));
    }

    // Peak memory of this process. macOS reports bytes, Linux KB. What cargo used is not included.
    let mut usage = unsafe { std::mem::zeroed::<libc::rusage>() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    let peak = usage.ru_maxrss / if cfg!(target_os = "macos") { 1024 * 1024 } else { 1024 };
    let name = Path::new(prefix).file_name().map(|it| it.to_string_lossy().into_owned()).unwrap_or_default();
    // The analyzer version is read from the Cargo.lock this tool was built with.
    let pinned = include_str!("Cargo.lock").split("name = \"ra_ap_hir\"\nversion = \"").nth(1);
    let analyzer = pinned.and_then(|it| it.split('"').next()).unwrap_or("?");
    eprintln!(
        "{name}: {} workspaces, {} crates, {} files on disk, {read} files read, {} call expressions, {} call sites ({inside} in repository, {outside} outside, {} unresolved), {} imports ({linked} in repository, {unlinked} unresolved), {} field places ({} in repository, {} unresolved) (ra_ap {}, configs {}, debug_assertions on, standard library {}, peak memory {peak}MB)",
        t.workspaces,
        t.crates,
        t.disk.len(),
        t.exprs,
        sites,
        unresolved.values().sum::<usize>(),
        t.links.len(),
        field_places.0,
        field_places.1,
        field_places.2,
        analyzer,
        configs.iter().map(|it| it.name.as_str()).collect::<Vec<_>>().join(" "),
        t.std,
    );
    // When several configs were analyzed, show how many more sites resolved as each config was added.
    for (config, resolved) in configs.iter().zip(&progress).filter(|_| configs.len() > 1) {
        eprintln!("  up to config {}: {resolved} sites resolved", config.name);
    }
    for (cause, count) in &unresolved {
        eprintln!("  unresolved sites {cause}: {count}");
    }
    // The five conditions that disabled the most sites via cfg. Shows which config to analyze next.
    let mut worst: Vec<_> = preds.iter().zip(&t.preds).filter(|(count, _)| **count > 0).collect();
    worst.sort_by(|a, b| b.0.cmp(a.0).then(a.1.cmp(b.1)));
    for (count, pred) in worst.iter().take(5) {
        eprintln!("    cfg({pred}): {count}");
    }
    for (why, count) in &skipped {
        eprintln!("  unread files {why}: {count}");
    }
    for (dir, error) in &t.failed {
        eprintln!("  could not load workspace {dir}: {error}");
    }
    for (dir, error) in &t.bare {
        eprintln!("  loaded workspace {dir} without dependency crates: {error}");
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 5 {
        eprintln!("usage: truth-rust <repository folder> <output prefix> <sysroot folder> <configs>");
        std::process::exit(2);
    }
    // The analyzer recurses deeply. Run it on a large stack.
    let work = std::thread::Builder::new().stack_size(1 << 30).spawn(move || run(&args[1], &args[2], &args[3], &args[4]));
    if let Err(error) = work.unwrap().join().unwrap() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
