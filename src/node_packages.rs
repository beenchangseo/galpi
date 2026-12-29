//! Resolves an import that names a package of this repository to that package's source.
//! The answer is the package an install at the workspace folder puts in reach of the importing file, whether or not that install or a build was done.
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    path::{Path, PathBuf},
};

use ignore::{IncrementalIgnore, gitignore::GitignoreBuilder};
use serde_json::Value;

use crate::{
    index::{above, ignore_matcher, parent, within},
    lang::{self, JS_ENTRY, JS_SOURCES, TS_DECLARATIONS, TS_SOURCES},
    typescript::TypeScriptImports,
};

/// Tells whether a repository-relative path is an indexed file.
pub(super) type Indexed<'a> = &'a dyn Fn(&str) -> rusqlite::Result<bool>;

/// The parts of a package.json that are read here. `contributes` of an editor extension can be most of the file.
const FIELDS: [&str; 13] = [
    "name", "version", "workspaces", "exports", "types", "typings", "main", "module", "source",
    "dependencies", "devDependencies", "optionalDependencies", "peerDependencies",
];

/// Names a framework gives to folders in a tsconfig it writes when it runs, so a fresh checkout has them nowhere: the framework's config file, how the import begins, and where the folder is, seen from that file.
/// SvelteKit: https://svelte.dev/docs/kit/$lib. Nuxt: https://nuxt.com/docs/api/nuxt-config#alias, where the sources are in `app` or, before version 4, at the top.
// shortcut: a config file that sets other folders (`kit.files.lib`, `srcDir`) is not read. If one is met, take the folder from it.
const GIVEN: [(&str, &str, &[&str]); 5] =
    [("svelte.config.", "$lib", &["src/lib"]), ("nuxt.config.", "~~", &[""]), ("nuxt.config.", "@@", &[""]), ("nuxt.config.", "~", &["app", ""]), ("nuxt.config.", "@", &["app", ""])];

struct Workspace {
    /// Folders of the packages the workspace lists.
    members: BTreeSet<String>,
    /// Whether an install links every member at the top, in reach of every file below. npm and yarn do. pnpm and lerna link what a package.json asks for.
    hoists: bool,
    /// Whether a version range gets the member it fits. pnpm takes it from outside unless `linkWorkspacePackages` is on, and links members for `workspace:` only.
    ranges: bool,
}

/// The packages of this repository. Paths are repository-relative, and the repository folder is "".
pub(super) struct NodePackages {
    root: PathBuf,
    /// Folder -> its package.json.
    manifests: BTreeMap<String, Value>,
    /// Package name -> folders of the packages with that name.
    names: HashMap<String, Vec<String>>,
    /// Folder that declares a workspace -> the workspace.
    workspaces: HashMap<String, Workspace>,
    /// Config files (`tsconfig*.json`), sorted.
    configs: Vec<String>,
    /// The config files `GIVEN` names.
    frameworks: Vec<String>,
    ignored: RefCell<IncrementalIgnore>,
    /// (package folder, subpath) -> its source. Used only within one refresh.
    solved: RefCell<HashMap<(String, String), Option<String>>>,
}

impl NodePackages {
    /// `configs` are the repository-relative paths of config files seen while walking.
    pub(super) fn new(root: &Path, configs: &[String]) -> NodePackages {
        let read = |path: &str| fs::read_to_string(root.join(path)).unwrap_or_default();
        let json = |path: &str| serde_json::from_str::<Value>(read(path).trim_start_matches('\u{feff}')).unwrap_or_default();
        let mut manifests: BTreeMap<String, Value> = BTreeMap::new();
        // Workspace folder -> its patterns, and if pnpm installs it, whether `linkWorkspacePackages` is on.
        let mut listed: BTreeMap<String, (Vec<String>, Option<bool>)> = BTreeMap::new();
        let (mut tsconfigs, mut frameworks) = (Vec::new(), Vec::new());
        for path in configs {
            let folder = parent(path).to_string();
            let (patterns, pnpm) = match path.rsplit('/').next().unwrap_or(path) {
                "package.json" => {
                    let mut manifest = json(path);
                    let Some(fields) = manifest.as_object_mut() else { continue };
                    fields.retain(|field, _| FIELDS.contains(&field.as_str()));
                    // yarn also takes `{ "packages": [...] }`.
                    let patterns = strings(&manifest["workspaces"]).chain(strings(&manifest["workspaces"]["packages"])).collect();
                    manifests.insert(folder.clone(), manifest);
                    (patterns, None)
                }
                "lerna.json" => (strings(&json(path)["packages"]).collect(), None),
                "pnpm-workspace.yaml" => {
                    let text = read(path);
                    let links = text.lines().filter_map(|line| line.strip_prefix("linkWorkspacePackages:")).any(|value| matches!(value.split_whitespace().next(), Some("true" | "deep")));
                    (pnpm_packages(&text), Some(links))
                }
                name => {
                    if name.starts_with("tsconfig") {
                        tsconfigs.push(path.clone());
                    } else if GIVEN.iter().any(|(config, ..)| name.starts_with(config)) {
                        frameworks.push(path.clone());
                    }
                    continue;
                }
            };
            let entry = listed.entry(folder).or_default();
            entry.0.extend(patterns);
            entry.1 = entry.1.or(pnpm);
        }
        tsconfigs.sort();
        let mut names: HashMap<String, Vec<String>> = HashMap::new();
        for (folder, manifest) in &manifests {
            if let Some(name) = manifest["name"].as_str() {
                names.entry(name.to_string()).or_default().push(folder.clone());
            }
        }
        let workspaces = listed
            .into_iter()
            .filter(|(_, (patterns, _))| !patterns.is_empty())
            .map(|(top, (patterns, pnpm))| {
                let hoists = pnpm.is_none() && manifests.get(&top).is_some_and(|manifest| !manifest["workspaces"].is_null());
                let members = members(&top, patterns, manifests.keys());
                (top, Workspace { members, hoists, ranges: pnpm != Some(false) })
            })
            .collect();
        NodePackages { root: root.to_path_buf(), manifests, names, workspaces, configs: tsconfigs, frameworks, ignored: RefCell::new(ignore_matcher(root)), solved: RefCell::default() }
    }

    pub(super) fn begin(&self) {
        self.solved.borrow_mut().clear();
    }

    /// The path `spec` would have in the package of this repository it names. If nothing tells several of that name apart, in the first of them.
    pub(super) fn missing(&self, from: &Path, spec: &str) -> Option<PathBuf> {
        let at = spec.match_indices('/').nth(spec.starts_with('@') as usize).map_or(spec.len(), |(at, _)| at);
        self.names.get(&spec[..at])?;
        let user = parent(from.strip_prefix(&self.root).ok()?.to_str()?);
        let twins = || self.fits(user, &spec[..at]).filter(|(.., fits)| fits.len() > 1).map(|(.., fits)| fits[0]);
        let folder = self.package(user, &spec[..at]).map(|(folder, _)| folder).or_else(twins)?;
        Some([folder, &spec[at..]].concat().into())
    }

    /// `found` is what the config files and installed packages lead to. It stays unless `spec` names a package of this repository and `found` is missing or a build output.
    pub(super) fn resolve(&self, imports: &TypeScriptImports, from: &Path, spec: &str, found: Option<PathBuf>, indexed: Indexed) -> rusqlite::Result<Option<PathBuf>> {
        // `@scope/name/sub/path` is the package `@scope/name` and the subpath `./sub/path`. The entry is `.`.
        let at = spec.match_indices('/').nth(spec.starts_with('@') as usize).map_or(spec.len(), |(at, _)| at);
        let name = &spec[..at];
        if !self.names.contains_key(name) {
            return Ok(match found {
                None => self.given(from, spec, indexed)?.map(|path| self.root.join(path)),
                found => found,
            });
        }
        let Some(from) = from.strip_prefix(&self.root).ok().and_then(Path::to_str) else { return Ok(found) };
        let inside = found.as_ref().and_then(|path| path.strip_prefix(&self.root).ok()).and_then(Path::to_str).filter(|rel| !rel.split('/').any(lang::skips));
        if let Some(rel) = inside
            && self.written(rel, indexed)?
        {
            return Ok(found);
        }
        let Some((folder, asked)) = self.package(parent(from), name) else { return Ok(found) };
        // An installed copy is what the compiler reads, unless the importer asks for the workspace's own package. pnpm can install that one as a copy too.
        // A source folder outside this one is no such copy: a worktree inside another checkout reaches the packages of that checkout through its links.
        let copied = inside.is_none() && found.iter().flat_map(|path| path.iter()).any(|part| part.to_str().is_some_and(lang::skips));
        if copied && !asked {
            return Ok(found);
        }
        let place = (folder.to_string(), format!(".{}", &spec[at..]));
        let known = self.solved.borrow().get(&place).cloned();
        let source = match known {
            Some(known) => known,
            None => {
                let source = self.source(imports, folder, &place.1, indexed)?;
                self.solved.borrow_mut().insert(place, source.clone());
                source
            }
        };
        Ok(source.map(|path| self.root.join(path)).or(found))
    }

    /// The folder of the nearest workspace above `folder` that has a package `name`, that workspace, and the folders of those packages.
    fn fits<'a, 'b>(&'a self, folder: &'b str, name: &str) -> Option<(&'b str, &'a Workspace, Vec<&'a str>)> {
        let folders = &self.names[name];
        above(folder).find_map(|top| {
            let workspace = self.workspaces.get(top)?;
            let mut fits: Vec<&str> = folders.iter().map(String::as_str).filter(|folder| workspace.members.contains(*folder)).collect();
            // The workspace folder is a package too. A member with the same name comes first.
            if fits.is_empty() {
                fits.extend(folders.iter().map(String::as_str).filter(|folder| *folder == top));
            }
            (!fits.is_empty()).then_some((top, workspace, fits))
        })
    }

    /// The file an import by one of the names in `GIVEN` means.
    fn given(&self, from: &Path, spec: &str, indexed: Indexed) -> rusqlite::Result<Option<String>> {
        let Some(from) = from.strip_prefix(&self.root).ok().and_then(Path::to_str) else { return Ok(None) };
        for (config, name, folders) in GIVEN {
            let Some(rest) = spec.strip_prefix(name).filter(|rest| rest.is_empty() || rest.starts_with('/')) else { continue };
            let Some(top) = above(parent(from)).find(|top| self.frameworks.iter().any(|path| parent(path) == *top && path[top.len()..].trim_start_matches('/').starts_with(config))) else { continue };
            for folder in folders {
                if let Some(path) = within(top, &format!("./{folder}{rest}"))
                    && let Some(file) = self.read_as(&path, indexed)?
                {
                    return Ok(Some(file));
                }
            }
        }
        Ok(None)
    }

    /// The folder of the package `name` means to files in `folder`, and whether it can only be the one in this repository (`workspace:`, a folder, a link, its own name).
    /// That some package.json has the name is not enough: a sample or a test fixture may carry the name of an outside package.
    fn package(&self, folder: &str, name: &str) -> Option<(&str, bool)> {
        let own = |folder: &str| self.manifests.get_key_value(folder).map(|(folder, manifest)| (folder.as_str(), manifest));
        // A package with `exports` can import itself by name.
        if let Some((at, manifest)) = above(folder).find_map(own)
            && manifest["name"] == name
            && !manifest["exports"].is_null()
        {
            return Some((at, true));
        }
        // A link that is there tells which package it is, for whatever reason it was made. The build behind it does not matter.
        let link = above(folder).map(|at| self.root.join(at).join("node_modules").join(name)).find(|link| link.exists());
        if let Some((at, _)) = link.and_then(|link| own(link.canonicalize().ok()?.strip_prefix(&self.root).ok()?.to_str()?)) {
            return Some((at, true));
        }
        let asked = above(folder).filter_map(own).find_map(|(at, manifest)| Some((at, wanted(manifest, name)?)));
        if let Some((at, range)) = asked
            && let Some(path) = ["file:", "link:", "portal:"].iter().find_map(|kind| range.strip_prefix(kind)).or(Some(range).filter(|range| range.starts_with('.')))
        {
            return own(&within(at, path)?).map(|(at, _)| (at, true));
        }
        let (top, workspace, fits) = self.fits(folder, name)?;
        let [one] = fits[..] else { return None };
        match asked {
            Some((_, range)) if range.starts_with("workspace:") => Some((one, true)),
            // A member that asks for another version gets that one from outside.
            Some((at, range)) if at == top || workspace.members.contains(at) => {
                (workspace.ranges && satisfies(self.manifests[one]["version"].as_str().unwrap_or_default(), range)).then_some((one, false))
            }
            // Not asked for, or by a package outside the workspace, which the install at the top does not read.
            // shortcut: a member named like a module of Node (`util`) is taken for it. If a repository has one, leave out Node's modules here.
            _ => workspace.hoists.then_some((one, false)),
        }
    }

    /// The source file of the package in `folder` for a subpath.
    fn source(&self, imports: &TypeScriptImports, folder: &str, key: &str, indexed: Indexed) -> rusqlite::Result<Option<String>> {
        let targets: Vec<(u8, String)> = targets(&self.manifests[folder], key).into_iter().filter_map(|(rank, target)| Some((rank, within(folder, &target)?))).collect();
        // A condition such as `source` or `development` may name the source of what the other conditions name.
        let mut named: BTreeSet<&str> = BTreeSet::new();
        for (_, target) in targets.iter().filter(|(_, target)| TS_SOURCES.contains(&cut(target).1)) {
            if indexed(target)? {
                named.insert(target);
            }
        }
        for (_, target) in targets.iter().filter(|(rank, _)| *rank < UNTAKEN) {
            if let Some(file) = self.read_as(target, indexed)? {
                return Ok(Some(file));
            }
            if named.len() == 1 {
                break;
            }
            if let Some(file) = self.built_from(imports, folder, key, target, indexed)? {
                return Ok(Some(file));
            }
        }
        Ok(named.pop_first().filter(|_| named.is_empty()).map(str::to_string))
    }

    /// Whether a path is a file someone wrote: indexed, or there and not ignored (`.d.ts` files are not indexed).
    fn written(&self, path: &str, indexed: Indexed) -> rusqlite::Result<bool> {
        Ok(indexed(path)? || (self.root.join(path).is_file() && !self.ignored.borrow_mut().matched(path, false).is_ignore()))
    }

    /// The written file the compiler reads for a path in package.json. TypeScript comes before the JavaScript the path names, and the path may leave out the extension or name a folder.
    fn read_as(&self, path: &str, indexed: Indexed) -> rusqlite::Result<Option<String>> {
        let (stem, extension) = cut(path);
        if lang::is_component(path) && self.written(path, indexed)? {
            return Ok(Some(path.to_string()));
        }
        let declared = TS_DECLARATIONS.contains(&extension);
        let beside = |extensions: &[&str], used: bool| extensions.iter().filter(|_| used).map(|extension| format!("{stem}.{extension}")).collect::<Vec<_>>();
        // A declaration file that is not there may be generated from the JavaScript next to it.
        for file in [beside(&TS_SOURCES, true), beside(&TS_DECLARATIONS, !declared), vec![path.to_string()], beside(&JS_SOURCES, declared || extension.is_empty())].concat() {
            if self.written(&file, indexed)? {
                return Ok(Some(file));
            }
        }
        match extension {
            "" => self.read_as(&join(path, JS_ENTRY), indexed),
            _ => Ok(None),
        }
    }

    /// The file a build turns into `target`: by `outDir` and `rootDir` of the package's config files, or else the same path under `src`, or else the same path in the package folder.
    /// The first of the three that has any file decides, and only if it has exactly one.
    fn built_from(&self, imports: &TypeScriptImports, folder: &str, key: &str, target: &str, indexed: Indexed) -> rusqlite::Result<Option<String>> {
        let (stem, extension) = cut(target);
        // A missing or ignored TypeScript file is generated source. No other file stands for it.
        if TS_SOURCES.contains(&extension) {
            return Ok(None);
        }
        let mut by_config = Vec::new();
        for config in self.configs.iter().filter(|path| parent(path) == folder) {
            let (outputs, from) = imports.build(&self.root.join(config));
            let relative = |path: &PathBuf| path.strip_prefix(&self.root).ok().and_then(Path::to_str).map(str::to_string);
            for rest in outputs.iter().filter_map(relative).filter_map(|output| below(&output, stem)) {
                match from.as_ref().and_then(relative) {
                    Some(from) => by_config.push(join(&from, rest)),
                    // Without `rootDir`, the paths start at the folder that holds all the sources.
                    None => by_config.extend([join(folder, rest), join(folder, &format!("src/{rest}"))]),
                }
            }
        }
        let (mut below_src, mut at_top) = (Vec::new(), Vec::new());
        let parts: Vec<&str> = below(folder, stem).unwrap_or_default().split('/').collect();
        let public: Vec<&str> = key.split('/').skip(1).collect();
        for from in 0..parts.len() {
            // The first folder is the output folder unless it is part of the public name (`./jsx-runtime` -> `jsx-runtime/index.js`).
            // More folders (`dist/esm/a.js`) are left out only if what is left is the public name.
            let fits = match from {
                0 => true,
                1 => !public.contains(&parts[0]) || self.ignored.borrow_mut().matched(join(folder, parts[0]), true).is_ignore(),
                _ if key == "." => from + 1 == parts.len(),
                _ => parts[from..] == public[..] || (parts[from..].last() == Some(&"index") && parts[from..parts.len() - 1] == public[..]),
            };
            if fits {
                let rest = parts[from..].join("/");
                below_src.push(join(folder, &format!("src/{rest}")));
                at_top.push(join(folder, &rest));
            }
        }
        // A bundle may have any name.
        if key == "." {
            below_src.push(join(folder, "src/index"));
            at_top.push(join(folder, "index"));
        }
        for stems in [by_config, below_src, at_top] {
            let mut fits: BTreeSet<String> = BTreeSet::new();
            for stem in &stems {
                for file in [stem.clone(), format!("{stem}/index")].iter().flat_map(|stem| TS_SOURCES.iter().chain(&JS_SOURCES).map(move |extension| format!("{stem}.{extension}"))) {
                    if indexed(&file)? {
                        fits.insert(file);
                        break;
                    }
                }
            }
            // JavaScript next to TypeScript is a stub that loads the build.
            if fits.iter().any(|file| TS_SOURCES.contains(&cut(file).1)) {
                fits.retain(|file| TS_SOURCES.contains(&cut(file).1));
            }
            if !fits.is_empty() {
                return Ok(fits.pop_first().filter(|_| fits.is_empty()));
            }
        }
        Ok(None)
    }
}

/// A path without its script extension, and the extension. The extension is empty if the path has none.
fn cut(path: &str) -> (&str, &str) {
    // `.d.ts` before `.ts`.
    let extension = TS_DECLARATIONS.iter().chain(&TS_SOURCES).chain(&JS_SOURCES).find(|extension| path.strip_suffix(**extension).is_some_and(|stem| stem.ends_with('.')));
    extension.map_or((path, ""), |extension| (&path[..path.len() - extension.len() - 1], extension))
}

/// The rest of `path` below `folder`. None if it is not below it.
fn below<'a>(folder: &str, path: &'a str) -> Option<&'a str> {
    if folder.is_empty() { Some(path) } else { path.strip_prefix(folder)?.strip_prefix('/') }
}

fn join(folder: &str, path: &str) -> String {
    if folder.is_empty() { path.to_string() } else { format!("{folder}/{path}") }
}

fn strings(list: &Value) -> impl Iterator<Item = String> + '_ {
    list.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string)
}

/// The list under `packages:` in pnpm-workspace.yaml.
// shortcut: reads one pattern a line, the way pnpm writes it. If a list in brackets shows up, read that too.
fn pnpm_packages(text: &str) -> Vec<String> {
    let lines = text.lines().skip_while(|line| !line.starts_with("packages:")).skip(1);
    lines
        .take_while(|line| line.starts_with([' ', '-', '#']) || line.trim().is_empty())
        .filter_map(|line| line.trim_start().strip_prefix('-'))
        .map(|item| item.split(" #").next().unwrap_or_default().trim().trim_matches(['"', '\'']).to_string())
        .collect()
}

/// The package folders below `top` that workspace patterns list. The patterns read like lines of an ignore file anchored at `top`.
fn members<'a>(top: &str, mut patterns: Vec<String>, folders: impl Iterator<Item = &'a String>) -> BTreeSet<String> {
    // What is left out is left out wherever it is written.
    patterns.sort_by_key(|pattern| pattern.starts_with('!'));
    let mut globs = GitignoreBuilder::new("");
    for pattern in &patterns {
        let (not, path) = pattern.strip_prefix('!').map_or(("", pattern.as_str()), |path| ("!", path));
        // A pattern that cannot be read lists nothing.
        let _ = globs.add_line(None, &format!("{not}/{}", path.trim_start_matches("./").trim_start_matches('/')));
    }
    let Ok(globs) = globs.build() else { return BTreeSet::new() };
    folders.filter(|folder| below(top, folder).is_some_and(|rest| !rest.is_empty() && globs.matched(rest, true).is_ignore())).cloned().collect()
}

/// The version or place a package.json asks for under `name`.
fn wanted<'a>(manifest: &'a Value, name: &str) -> Option<&'a str> {
    ["dependencies", "devDependencies", "optionalDependencies", "peerDependencies"].iter().find_map(|kind| manifest[kind][name].as_str())
}

/// Targets from this rank on are under a condition TypeScript does not take on its own (`browser`, `source`).
const UNTAKEN: u8 = 16;

/// The paths package.json gives for a subpath (`.` for the entry), each with its rank. The compiler's first choice comes first.
fn targets(manifest: &Value, key: &str) -> Vec<(u8, String)> {
    let exports = &manifest["exports"];
    if exports.is_null() {
        if key != "." {
            return vec![(0, key.to_string())];
        }
        let field = |name: &&str| manifest[name].as_str().map(str::to_string);
        let mut found: Vec<(u8, String)> = ["types", "typings", "main", "module"].iter().filter_map(field).map(|target| (0, target)).collect();
        if found.is_empty() {
            found.push((0, JS_ENTRY.to_string()));
        }
        found.extend(field(&"source").map(|target| (UNTAKEN, target)));
        return found;
    }
    let mut found = Vec::new();
    match exports.as_object().filter(|keys| keys.keys().any(|key| key.starts_with('.'))) {
        None if key == "." => flatten(exports, 1, false, "", &mut found),
        None => {}
        Some(keys) => {
            // The longest start wins, then the longest pattern.
            let patterns = keys.iter().filter_map(|(pattern, value)| {
                let (head, tail) = pattern.split_once('*')?;
                let star = key.strip_prefix(head)?.strip_suffix(tail)?;
                Some(((head.len(), pattern.len()), value, star))
            });
            let exact = keys.get(key).map(|value| (value, ""));
            if let Some((value, star)) = exact.or_else(|| patterns.max_by_key(|(length, ..)| *length).map(|(_, value, star)| (value, star))) {
                flatten(value, 1, false, star, &mut found);
            }
        }
    }
    found.sort_by_key(|(rank, _)| *rank);
    found
}

/// Collects the targets below one value of `exports`. `weight` is that of the least likely condition on the way.
fn flatten(value: &Value, weight: u8, types: bool, star: &str, found: &mut Vec<(u8, String)>) {
    match value {
        Value::String(target) => found.push((weight * 2 + !types as u8, target.replace('*', star))),
        Value::Array(options) => options.iter().for_each(|value| flatten(value, weight, types, star, found)),
        Value::Object(conditions) => conditions.iter().for_each(|(condition, value)| {
            let own = match condition.as_str() {
                "import" | "default" => 1,
                "node" => 2,
                "require" => 4,
                name if name == "types" || name.starts_with("types@") => 0,
                _ => UNTAKEN / 2,
            };
            flatten(value, weight.max(own), types || own == 0, star, found);
        }),
        _ => {}
    }
}

/// Whether a version is in an npm range. A prerelease counts as its release, except where one version is written out.
fn satisfies(version: &str, range: &str) -> bool {
    let numbers = |text: &str| text.split(['-', '+']).next().unwrap_or_default().split('.').map_while(|number| number.parse::<u64>().ok()).collect::<Vec<_>>();
    let filled = |given: &[u64]| [0, 1, 2].map(|at| given.get(at).copied().unwrap_or(0));
    let have = filled(&numbers(version));
    range.split("||").any(|set| {
        let set = set.split_once(" - ").map_or(set.to_string(), |(from, to)| format!(">={from} <={to}"));
        // An operator may stand apart from its version (`>= 1.2`).
        let mut operator = String::new();
        set.split_whitespace().all(|part| {
            let wanted = part.trim_start_matches(['<', '>', '=', '^', '~']);
            operator += &part[..part.len() - wanted.len()];
            if wanted.is_empty() {
                return true;
            }
            let operator = std::mem::take(&mut operator);
            let wanted = wanted.trim_start_matches('v');
            let given = numbers(wanted);
            // `*` takes any version. A tag (`latest`), an alias (`npm:`) or an address asks for something outside.
            let Some(last) = given.len().checked_sub(1) else { return matches!(wanted, "*" | "x" | "X") };
            let low = filled(&given);
            // The first version that differs from `low` at or before the number at `at`.
            let past = |at: usize| {
                let mut next = low;
                next[at] += 1;
                next[at + 1..].fill(0);
                next
            };
            match operator.as_str() {
                ">=" => have >= low,
                ">" => have >= past(last),
                "<" => have < low,
                "<=" => have < past(last),
                "^" => have >= low && have < past(given.iter().position(|number| *number > 0).unwrap_or(last)),
                "~" => have >= low && have < past(last.min(1)),
                _ if last == 2 => version == wanted,
                _ => have >= low && have < past(last),
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tells_whether_a_version_is_in_an_npm_range() {
        for (version, range) in [
            ("12.6.3", "12.6.3"), ("12.6.3", "^12.0.0"), ("12.6.3", "~12.6.0"), ("12.6.3", "12.x"), ("12.6.3", "12"), ("12.6.3", "*"), ("12.6.3", ""), ("12.6.3", ">=12"),
            ("12.6.3", ">= 12.1 < 13"), ("12.6.3", "11 || 12"), ("12.6.3", "12.0 - 12.6"), ("12.6.3", "v12.6.3"), ("0.2.5", "^0.2.3"), ("0.0.3", "^0.0.3"), ("5.0.0-beta.3", "^5.0.0-beta.1"),
            ("5.0.0-beta.3", "5.0.0-beta.3"), ("12.6.3", ">12.6.2"), ("12.6.3", "<=12.6"),
        ] {
            assert!(satisfies(version, range), "{version} in {range}");
        }
        for (version, range) in [
            ("12.6.3", "12.6.2"), ("12.6.3", "^11.0.0"), ("12.6.3", "~12.5.0"), ("10.0.0", "^2.8.0"), ("12.6.3", "<12"), ("12.6.3", ">12"), ("0.3.0", "^0.2.3"), ("0.0.4", "^0.0.3"),
            ("5.0.0-beta.3", "5.0.0-beta.2"), ("12.6.3", "latest"), ("12.6.3", "npm:other@12.6.3"), ("12.6.3", "github:a/b"), ("12.6.3", "catalog:"), ("12.6.3", "13 - 14"),
        ] {
            assert!(!satisfies(version, range), "{version} not in {range}");
        }
    }

    #[test]
    fn lists_what_a_package_gives_for_a_subpath_in_the_compilers_order() {
        let of = |manifest: Value, key: &str| targets(&manifest, key).into_iter().filter(|(rank, _)| *rank < UNTAKEN).map(|(_, target)| target).collect::<Vec<_>>();
        assert_eq!(of(json!({ "main": "a.js", "types": "a.d.ts" }), "."), ["a.d.ts", "a.js"]);
        assert_eq!(of(json!({}), "."), ["index.js"]);
        assert_eq!(of(json!({ "main": "a.js" }), "./lib/b"), ["./lib/b"]);
        assert_eq!(of(json!({ "exports": "./a.js" }), "."), ["./a.js"]);
        assert!(of(json!({ "exports": "./a.js", "main": "b.js" }), "./b").is_empty(), "exports closes every other path");
        let conditions = json!({ "exports": { ".": { "browser": "./w.js", "require": { "types": "./r.d.ts", "default": "./r.js" }, "node": "./n.js", "import": { "default": "./i.js", "types": "./i.d.ts" } } } });
        assert_eq!(of(conditions, "."), ["./i.d.ts", "./i.js", "./n.js", "./r.d.ts", "./r.js"]);
        let patterns = json!({ "exports": { "./*": "./*.js", "./*.js": "./*.js", "./deep/*": "./out/*.js", "./deep/no/*": null } });
        assert_eq!(of(patterns.clone(), "./a/b"), ["./a/b.js"]);
        assert_eq!(of(patterns.clone(), "./a.js"), ["./a.js"]);
        assert_eq!(of(patterns.clone(), "./deep/c"), ["./out/c.js"]);
        assert!(of(patterns, "./deep/no/c").is_empty());
    }

    #[test]
    fn tells_workspace_members_by_the_patterns() {
        let folders = ["", "docs", "docs/old", "packages/a", "packages/a/test/fix", "packages/plug-b", "x/packages/c", ".tool"].map(String::from);
        let of = |top: &str, patterns: &[&str]| members(top, patterns.iter().map(|pattern| pattern.to_string()).collect(), folders.iter()).into_iter().collect::<Vec<_>>();
        assert_eq!(of("", &["packages/*"]), ["packages/a", "packages/plug-b"]);
        assert_eq!(of("", &["!**/test/**", "./packages/**", "docs"]), ["docs", "packages/a", "packages/plug-b"]);
        assert_eq!(of("", &["packages/{a,z}", "packages/plug-*", ".tool"]), [".tool", "packages/a", "packages/plug-b"]);
        assert_eq!(of("x", &["packages/*"]), ["x/packages/c"]);
        assert_eq!(pnpm_packages("# all\npackages:\n  - packages/*  # code\n\n  # more\n  - '!**/test/**'\n  - \"docs\"\ncatalog:\n  - no\n"), ["packages/*", "!**/test/**", "docs"]);
        assert_eq!(pnpm_packages("packages:\n- docs\nother: 1\n"), ["docs"]);
    }
}
