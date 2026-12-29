//! Component files (`.svelte`, `.vue`, `.astro`) as TypeScript. The scripts stay as written and the markup becomes code that runs and names what it does, each word on the line it was on.
//!
//! The markup is the body of a function, the component: `COMPONENT`, the default export of the file (`Extractor::extract` gives it the name of the file).
//! - `<Card a={x} {b}>` is `Card({ "a": (x), "b": (b) });`, and an element that is no component the same without `Card`. Attributes that hold no code are left out.
//! - Svelte: `{#each list as item, i (key)}` is `for (const item of (list)) { let i: any; (key);`, `use:act={x}` is `act(0, (x))`, and `$store` is `(store as any)`: what a store holds is not known.
//! - Vue: `v-for` is the same loop around its element, `@click="save(1)"` is `($event: any) => { save(1) }`, and `#item="{ row }"` declares row for what is inside.
//! - Astro: markup is a value (`{list.map((row) => <li>{row}</li>)}`), so elements are arrays of what is in them.
use std::{collections::HashSet, fmt::Write};

use crate::lang::{Framework as Kind, framework};

/// The name of the function the markup becomes.
pub(crate) const COMPONENT: &str = "$component";

/// What Svelte itself calls `$name` (https://svelte.dev/docs/svelte/what-are-runes). Any other is the value of the store `name`.
const RUNES: [&str; 7] = ["$state", "$derived", "$effect", "$props", "$bindable", "$inspect", "$host"];

/// Elements without an end tag (https://html.spec.whatwg.org/#void-elements).
const VOID: [&str; 14] = ["area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source", "track", "wbr"];

/// The name a component goes by: that of its file (`my-card.vue` is `MyCard`, `+page.svelte` is `Page`).
pub(crate) fn name(path: &str) -> Option<String> {
    framework(path)?;
    let name = pascal(path.rsplit('/').next()?.rsplit_once('.')?.0);
    Some(if name.is_empty() { "Component".to_string() } else { name })
}

fn pascal(name: &str) -> String {
    let words = name.split(|c: char| !word(c)).filter(|part| !part.is_empty());
    words.flat_map(|part| part.chars().take(1).flat_map(char::to_uppercase).chain(part.chars().skip(1))).collect()
}

/// The TypeScript a component file stands for, with as many lines. None for any other file.
pub(crate) fn typescript(path: &str, text: &str) -> Option<String> {
    let kind = framework(path)?;
    let mut file = File { kind, text, at: 0, out: String::with_capacity(text.len() + 200), open: Vec::new(), body: Body::Before, given: false, within: false, plain: HashSet::new() };
    if kind == Kind::Astro {
        file.front();
    }
    if kind == Kind::Svelte {
        file.plain = declared(text).filter(|name| name.starts_with('$')).collect();
    }
    file.given = kind == Kind::Vue && file.scripts().any(|script| script.contains("export default"));
    while file.at < text.len() {
        file.step();
    }
    if file.body == Body::Before && !file.given {
        file.begin();
    }
    file.end();
    Some(file.out)
}

/// How far the function of the component is.
#[derive(PartialEq)]
enum Body {
    Before,
    Within,
    /// A script stood between: more markup is a block of its own.
    After,
}

/// An element or a block (`#if`) that has begun, and what ends what it opened.
struct Open {
    name: String,
    end: String,
}

struct Attribute {
    name: (usize, usize),
    value: Value,
}

#[derive(Clone, Copy)]
enum Value {
    None,
    /// `{code}` in Svelte and Astro, `"code"` in Vue.
    Code(usize, usize),
    /// `"text {code} text"`.
    Text(usize, usize),
}

struct File<'a> {
    kind: Kind,
    text: &'a str,
    at: usize,
    out: String,
    open: Vec<Open>,
    body: Body,
    /// The script says what the component is (`export default { .. }`).
    given: bool,
    /// Whether this markup is part of an expression (Astro).
    within: bool,
    /// Variables that begin with `$` and are no stores (Svelte).
    plain: HashSet<&'a str>,
}

impl<'a> File<'a> {
    fn rest(&self) -> &'a str {
        &self.text[self.at..]
    }

    /// Goes on to `at`. Of what is between, only the lines stay.
    fn advance(&mut self, at: usize) {
        if at > self.at {
            let lines = self.text[self.at..at].bytes().filter(|byte| *byte == b'\n').count();
            self.out.extend(std::iter::repeat_n('\n', lines));
            self.at = at;
        }
    }

    /// Goes past the next `mark`, or to the end.
    fn past(&mut self, mark: &str) {
        self.advance(self.rest().find(mark).map_or(self.text.len(), |found| self.at + found + mark.len()));
    }

    /// The code Astro writes before the markup, between two lines of `---`.
    fn front(&mut self) {
        let start = self.text.len() - self.text.trim_start().len();
        if self.text[start..].starts_with("---") {
            self.advance(start + 3);
            let end = self.rest().find("\n---").map_or(self.text.len(), |found| self.at + found + 1);
            self.out.push_str(&self.text[self.at..end]);
            self.at = end;
            self.advance((end + 3).min(self.text.len()));
        }
    }

    /// The scripts of a Vue file.
    fn scripts(&self) -> impl Iterator<Item = &'a str> {
        self.text.split("<script").skip(1).filter_map(|part| part.split("</script").next())
    }

    fn step(&mut self) {
        let rest = self.rest();
        let next = |at: usize| rest[at..].chars().next();
        if rest.starts_with("<!--") {
            return self.past("-->");
        }
        if rest.starts_with("</") {
            let name = named(&rest[2..]);
            self.past(">");
            return self.close(name);
        }
        if rest.starts_with('<') && next(1).is_some_and(|c| c.is_alphabetic() || c == '>' && self.kind == Kind::Astro) {
            return self.tag();
        }
        match self.kind {
            Kind::Vue if !self.open.is_empty() && rest.starts_with("{{") => {
                let end = rest.find("}}").map_or(self.text.len(), |found| self.at + found);
                self.advance(self.at + 2);
                self.value(end);
                self.advance((end + 2).min(self.text.len()));
            }
            Kind::Svelte if rest.starts_with('{') => self.brace(),
            Kind::Astro if rest.starts_with('{') => {
                self.begin();
                self.advance(self.at + 1);
                self.out.push_str("[");
                self.code(self.text.len());
                self.out.push_str("], ");
                self.advance((self.at + 1).min(self.text.len()));
            }
            _ => {
                let mark = |c: char| c == '<' || c == '{';
                let from = next(0).map_or(0, char::len_utf8);
                self.advance(rest[from..].find(mark).map_or(self.text.len(), |found| self.at + from + found));
            }
        }
    }

    /// Begins the function of the component, at the first markup.
    fn begin(&mut self) {
        let array = if self.kind == Kind::Astro { "[" } else { "" };
        match self.body {
            Body::Within => return,
            Body::Before if !self.given => write!(self.out, " export default async function {COMPONENT}() {{ {array}").expect("a text takes all"),
            _ => write!(self.out, " {{ {array}").expect("a text takes all"),
        }
        self.body = Body::Within;
    }

    fn end(&mut self) {
        self.shut(0);
        if self.body == Body::Within {
            // What a component shows to those that hold it is what its function gives.
            let shown = self.kind == Kind::Vue && self.scripts().any(|script| script.contains("defineExpose("));
            self.out.push_str(if self.kind == Kind::Astro { "]; }" } else if shown { " return defineExpose; }" } else { " }" });
            self.body = Body::After;
        }
    }

    /// Ends what was opened after the first `kept`.
    fn shut(&mut self, kept: usize) {
        while self.open.len() > kept {
            let ended = self.open.pop().expect("there are more");
            self.out.push_str(&ended.end);
        }
    }

    /// An end tag or `{/if}`. One that ends nothing says nothing.
    fn close(&mut self, name: &str) {
        if let Some(at) = self.open.iter().rposition(|open| open.name == name) {
            self.shut(at);
        }
    }

    /// `(code)` up to `end`, if there is any.
    fn value(&mut self, end: usize) {
        if blank(&self.text[self.at..end]) {
            return self.advance(end);
        }
        self.out.push('(');
        self.code(end);
        self.out.push_str(if self.kind == Kind::Astro { "), " } else { "); " });
    }

    fn tag(&mut self) {
        let name = named(&self.rest()[1..]);
        let (attributes, end, mut closed) = self.attributes(self.at + 1 + name.len());
        let root = self.open.is_empty();
        if name == "script" || name == "style" {
            let inside = &self.text[end..];
            let close = inside.find(if name == "script" { "</script" } else { "</style" }).map_or(self.text.len(), |found| end + found);
            // A script in the markup is the browser's, but Astro compiles those too.
            if name == "script" && !closed && self.within {
                // shortcut: `import` cannot stand in a function, so a script in an expression that has one counts as a file with an error. Write it as `await import()` if that turns out common.
                self.advance(end);
                self.out.push_str("(async () => { ");
                self.script(close);
                self.out.push_str("})(), ");
            } else if name == "script" && !closed && (root || self.kind == Kind::Astro) {
                self.end();
                self.advance(end);
                self.script(close);
            }
            self.advance(if closed { end } else { close });
            if !closed {
                self.past(">");
            }
            return;
        }
        let called = |attribute: &Attribute, name: &str| &self.text[attribute.name.0..attribute.name.1] == name;
        let foreign = attributes.iter().any(|attribute| called(attribute, "lang") && !matches!(attribute.value, Value::Code(from, to) if &self.text[from..to] == "html"));
        // Of what else a Vue file has only the template is markup, unless it is written in another language.
        if self.kind == Kind::Vue && root && (name != "template" || foreign) {
            let close = format!("</{name}");
            self.advance(end);
            if !closed {
                self.advance(self.text.rfind(&close).unwrap_or(self.text.len()));
                self.past(">");
            }
            return;
        }
        self.begin();
        closed |= VOID.contains(&name);
        let component = match self.kind {
            Kind::Vue if name.contains('-') => pascal(name),
            _ if name.starts_with(char::is_uppercase) || name.contains('.') => name.to_string(),
            _ => String::new(),
        };
        let mut inner = Open { name: name.to_string(), end: String::new() };
        write!(self.out, "{component}({{ ").expect("a text takes all");
        for attribute in attributes {
            self.attribute(&attribute, &mut inner);
        }
        self.out.push_str(if self.kind == Kind::Astro { "}), [" } else { "}); " });
        if self.kind == Kind::Astro {
            inner.end.push_str("], ");
        }
        self.advance(end);
        // What a slot hands over is declared for what is inside.
        if let Some(at) = inner.end.find('\0') {
            let declared = inner.end.split_off(at);
            self.out.push_str(&declared[1..]);
            inner.end.push_str("} ");
        }
        self.open.push(inner);
        if closed {
            self.shut(self.open.len() - 1);
        }
    }

    /// The attributes from `at` on, where the tag ends, and whether it ends itself (`/>`).
    fn attributes(&self, mut at: usize) -> (Vec<Attribute>, usize, bool) {
        let text = self.text;
        let mut found = Vec::new();
        while let Some(c) = text[at..].chars().next() {
            let rest = &text[at..];
            if c == '>' {
                return (found, at + 1, false);
            } else if rest.starts_with("/>") {
                return (found, at + 2, true);
            } else if rest.starts_with("//") || rest.starts_with("/*") {
                at = token(text, at, None);
            } else if c == '{' && self.kind != Kind::Vue {
                let end = balanced(text, at + 1);
                found.push(Attribute { name: (at, at), value: Value::Code(at + 1, end) });
                at = (end + 1).min(text.len());
            } else if c.is_whitespace() || matches!(c, '/' | '=' | '"' | '\'') {
                at += c.len_utf8();
            } else {
                let mut end = at;
                // `#[name]` and `:[key + '>']` in Vue.
                while let Some(c) = text[end..].chars().next().filter(|c| !c.is_whitespace() && !matches!(c, '=' | '>') && !text[end..].starts_with("/>")) {
                    end = if c == '[' && self.kind == Kind::Vue { (balanced(text, end + 1) + 1).min(text.len()) } else { end + c.len_utf8() };
                }
                let name = (at, end);
                at = end;
                let after = text[at..].trim_start();
                let mut value = Value::None;
                if let Some(given) = after.strip_prefix('=') {
                    let given = given.trim_start();
                    at = text.len() - given.len();
                    (value, at) = self.given_value(at);
                }
                found.push(Attribute { name, value });
            }
        }
        (found, text.len(), true)
    }

    /// What is after the `=` of an attribute, and where it ends.
    fn given_value(&self, at: usize) -> (Value, usize) {
        let text = self.text;
        let first = text[at..].chars().next().unwrap_or('>');
        if first == '{' && self.kind != Kind::Vue {
            let end = balanced(text, at + 1);
            return (Value::Code(at + 1, end), (end + 1).min(text.len()));
        }
        if first == '`' && self.kind == Kind::Astro {
            let end = token(text, at, None);
            return (Value::Code(at, end), end);
        }
        let quote = matches!(first, '"' | '\'').then_some(first);
        let start = at + usize::from(quote.is_some());
        let mut end = start;
        while let Some(c) = text[end..].chars().next().filter(|c| quote.map_or(!c.is_whitespace() && *c != '>', |quote| *c != quote)) {
            // The code in a Svelte text may have quotes of its own.
            end = if c == '{' && self.kind == Kind::Svelte { (balanced(text, end + 1) + 1).min(text.len()) } else { end + c.len_utf8() };
        }
        let value = if self.kind == Kind::Vue { Value::Code(start, end) } else { Value::Text(start, end) };
        (value, (end + usize::from(quote.is_some())).min(text.len()))
    }

    fn attribute(&mut self, attribute: &Attribute, inner: &mut Open) {
        let text = self.text;
        let name = &text[attribute.name.0..attribute.name.1];
        self.advance(attribute.name.0);
        if self.kind == Kind::Vue {
            return self.directive(name, attribute.value, inner);
        }
        let (kind, of) = name.split_once(':').filter(|_| self.kind == Kind::Svelte).unwrap_or(("", name));
        match (kind, attribute.value) {
            // `use:act={x}`, `in:fade|local={{ y: 1 }}`
            ("use" | "in" | "out" | "transition" | "animate", value) => {
                write!(self.out, "\"{kind}\": {}(0, ", of.split('|').next().unwrap_or(of)).expect("a text takes all");
                if let Value::Code(from, to) = value {
                    self.advance(from);
                    self.code(to);
                }
                self.out.push_str("), ");
            }
            ("let", value) => {
                let named = if let Value::Code(from, to) = value { flat(&text[from..to]) } else { of.to_string() };
                declare(inner, &format!("let {named}: any = 0 as any;"));
            }
            ("bind" | "class" | "style", Value::None) => write!(self.out, "\"{of}\": ({of}), ").expect("a text takes all"),
            (_, Value::None) => {}
            (_, Value::Code(from, to)) => {
                let code = text[from..to].trim();
                if blank(code) {
                    return;
                }
                let start = to - text[from..to].trim_start().len();
                self.advance(start);
                let key = if name.is_empty() { code.trim_start_matches('$') } else if kind == "bind" { of } else { name };
                if let Some(spread) = code.strip_prefix("...").filter(|_| name.is_empty()) {
                    self.advance(start + code.len() - spread.len());
                    self.out.push_str("...(");
                } else if let Some(attached) = code.strip_prefix("@attach").filter(|_| name.is_empty()) {
                    self.advance(start + code.len() - attached.len());
                    self.out.push_str("\"@attach\": (");
                } else {
                    write!(self.out, "{}: (", serde_json::Value::from(key)).expect("a text takes all");
                }
                self.code(to);
                self.out.push_str("), ");
            }
            (_, Value::Text(from, to)) if self.kind == Kind::Svelte && text[from..to].contains('{') => {
                write!(self.out, "{}: [", serde_json::Value::from(name)).expect("a text takes all");
                self.advance(from);
                while let Some(start) = text[self.at..to].find('{') {
                    self.advance(self.at + start + 1);
                    let end = balanced(text, self.at).min(to);
                    if !blank(&text[self.at..end]) {
                        self.out.push('(');
                        self.code(end);
                        self.out.push_str("), ");
                    }
                    self.advance((end + 1).min(to));
                }
                self.out.push_str("], ");
            }
            _ => {}
        }
    }

    /// An attribute of Vue. Only those that begin with `v-`, `:`, `@`, `#` or `.` hold code.
    fn directive(&mut self, name: &str, value: Value, inner: &mut Open) {
        let text = self.text;
        let named = |of: &str| of.split('.').next().unwrap_or(of).to_string();
        let Value::Code(from, to) = value else {
            // `:item` is `:item="item"`.
            if let Some(of) = name.strip_prefix(':').or_else(|| name.strip_prefix("v-bind:")).map(named).filter(|of| of.chars().all(|c| word(c) || c == '-')) {
                let mut camel = if of.contains('-') { pascal(&of) } else { of.clone() };
                camel.get_mut(..1).into_iter().for_each(str::make_ascii_lowercase);
                write!(self.out, "\"{of}\": ({camel}), ").expect("a text takes all");
            }
            return;
        };
        if blank(&text[from..to]) || !name.starts_with(['v', ':', '@', '#', '.']) && !matches!(name, "slot-scope") || name.starts_with('v') && !name.starts_with("v-") {
            return;
        }
        if name == "v-for" {
            let code = &text[from..to];
            let Some((of, list)) = [" in ", " of "].iter().filter_map(|mark| outside(code, mark).next()).min().map(|at| (&code[..at], from + at + 4)) else { return };
            let of = of.trim().trim_start_matches('(');
            let mut names = split(of.trim_end_matches(')')).into_iter().map(flat);
            write!(self.out, "}}); for (const {} of (", names.next().unwrap_or_default()).expect("a text takes all");
            self.advance(list);
            self.decoded(to);
            self.out.push_str(")) { ");
            for other in names.filter(|other| !other.is_empty()) {
                write!(self.out, "let {other}: any; ").expect("a text takes all");
            }
            self.out.push_str("({ ");
            return inner.end.insert_str(0, "} ");
        }
        if name.starts_with('#') || name == "slot-scope" || name == "v-slot" || name.starts_with("v-slot:") {
            return declare(inner, &format!("const {} = 0 as any;", flat(&text[from..to])));
        }
        self.advance(from);
        if name == "v-bind" || name == "v-on" {
            self.out.push_str("...(");
        } else {
            let of = name.strip_prefix("v-bind").or_else(|| name.strip_prefix("v-on")).unwrap_or(name).trim_start_matches([':', '@', '.']);
            write!(self.out, "{}: (", serde_json::Value::from(named(of))).expect("a text takes all");
        }
        let code = text[from..to].trim();
        // A function or the name of one is called with the event. Anything else runs as it is.
        let function = code.chars().all(|c| word(c) || c == '.') || outside(code, "=>").next().is_some_and(|at| !code[..at].contains(['{', ';']) || code.starts_with('(')) || code.starts_with("function") || code.starts_with("async");
        let runs = (name.starts_with('@') || name.starts_with("v-on:")) && !function;
        self.out.push_str(if runs { "($event: any) => { " } else { "" });
        self.decoded(to);
        self.out.push_str(if runs { " }), " } else { "), " });
    }

    /// The code of a Vue attribute up to `end`, where `&amp;` may stand for `&`.
    fn decoded(&mut self, end: usize) {
        let code = &self.text[self.at..end];
        let plain = [("&lt;", "<"), ("&gt;", ">"), ("&quot;", "\""), ("&#39;", "'"), ("&amp;", "&")].iter().fold(code.to_string(), |code, (from, to)| code.replace(from, to));
        self.out.push_str(&plain);
        self.at = end;
    }

    /// A `{..}` of Svelte: a value, or a block that begins, goes on or ends.
    fn brace(&mut self) {
        let text = self.text;
        self.begin();
        let closes = |name: &str| self.rest()[1..].trim_start().strip_prefix('/').is_some_and(|rest| rest.starts_with(name));
        // `{/if}` begins like a regular expression.
        let end = if ["if", "each", "await", "key", "snippet"].iter().any(|name| closes(name)) { self.rest().find('}').map_or(text.len(), |found| self.at + found) } else { balanced(text, self.at + 1) };
        let after = (end + 1).min(text.len());
        let code = &text[self.at + 1..end];
        let start = end - code.trim_start().len();
        let code = &text[start..end];
        let mark = code.split(|c: char| !(c.is_alphanumeric() || "#:/@".contains(c))).next().unwrap_or("");
        let from = start + mark.len();
        let block = |name: &str, end: &str| Open { name: name.to_string(), end: end.to_string() };
        match mark {
            "#if" => {
                self.around("if (", from, end, ") { ");
                self.open.push(block("if", "} "));
            }
            ":else" => {
                let Some(at) = self.open.iter().rposition(|open| matches!(open.name.as_str(), "if" | "each")) else { return self.advance(after) };
                self.shut(at + 1);
                let again = code[mark.len()..].trim_start().strip_prefix("if").filter(|rest| !rest.starts_with(word));
                match again {
                    Some(rest) => self.around("} else if (", end - rest.len(), end, ") { "),
                    None => self.out.push_str(if self.open[at].name == "if" { "} else { " } else { "} { " }),
                }
            }
            "#each" => self.each(from, end),
            "#await" => {
                let inside = &text[from..end];
                let given = [" then", " catch"].iter().filter_map(|mark| Some((outside(inside, mark).last()?, *mark))).max();
                let to = given.map_or(end, |(at, _)| from + at);
                self.around("{ const $await = (", from, to, "); { ");
                if let Some((at, mark)) = given {
                    self.settled(mark == " then", &inside[at + mark.len()..]);
                }
                self.open.push(block("await", "} } "));
            }
            ":then" | ":catch" => {
                let Some(at) = self.open.iter().rposition(|open| open.name == "await") else { return self.advance(after) };
                self.shut(at + 1);
                self.out.push_str("} { ");
                self.settled(mark == ":then", &code[mark.len()..]);
            }
            "#key" => {
                self.around("(", from, end, "); { ");
                self.open.push(block("key", "} "));
            }
            "#snippet" => {
                self.around("async function ", from, end, " { ");
                self.open.push(block("snippet", "} "));
            }
            "@const" => self.around("const ", from, end, "; "),
            "const" | "let" => self.around("", start, end, "; "),
            "@debug" => {}
            "@render" | "@html" => {
                self.advance(from);
                self.value(end);
            }
            "/if" | "/each" | "/await" | "/key" | "/snippet" => self.close(&mark[1..]),
            _ => {
                self.advance(start);
                self.value(end);
            }
        }
        self.advance(after);
    }

    fn around(&mut self, before: &str, from: usize, to: usize, after: &str) {
        self.advance(from);
        self.out.push_str(before);
        self.code(to);
        self.out.push_str(after);
    }

    /// What `{:then value}` or `{:catch error}` declares.
    fn settled(&mut self, then: bool, name: &str) {
        if !blank(name) {
            write!(self.out, "const {} = {}; ", flat(name), if then { "await $await" } else { "0 as any" }).expect("a text takes all");
        }
    }

    /// `list as item, i (key)`
    fn each(&mut self, from: usize, end: usize) {
        let inside = &self.text[from..end];
        let (list, rest) = outside(inside, " as ").last().map_or((inside, ""), |at| (&inside[..at], inside[at + 4..].trim_start()));
        let item = if rest.starts_with(['{', '[']) { (balanced(rest, 1) + 1).min(rest.len()) } else { rest.find(|c| !word(c)).unwrap_or(rest.len()) };
        let (item, rest) = rest.split_at(item);
        write!(self.out, "for (const {} of (", if item.is_empty() { "$item".to_string() } else { flat(item) }).expect("a text takes all");
        self.advance(from);
        self.code(from + list.len());
        self.out.push_str(")) { ");
        let rest = rest.trim_start();
        let index: String = rest.strip_prefix(',').unwrap_or("").trim_start().chars().take_while(|c| word(*c)).collect();
        if !index.is_empty() {
            write!(self.out, "let {index}: any; ").expect("a text takes all");
        }
        if let Some(at) = rest.find('(') {
            self.advance(end - rest.len() + at);
            self.code(end);
            self.out.push_str("; ");
        }
        self.open.push(Open { name: "each".to_string(), end: "} ".to_string() });
    }

    /// A script up to `end`.
    fn script(&mut self, end: usize) {
        if !self.given {
            self.code(end);
        } else {
            let code = &self.text[self.at..end];
            // The component has the name of its file, as the others.
            let named = code.split_once("export default").filter(|(_, what)| !what.trim_start().starts_with("class") && !what.trim_start().starts_with("function"));
            match named {
                Some((before, what)) => write!(self.out, "{before}const {COMPONENT} ={what}").expect("a text takes all"),
                None => self.out.push_str(code),
            }
            if named.is_some() {
                write!(self.out, "; export {{ {COMPONENT} as default }};").expect("a text takes all");
            }
            self.at = end;
        }
        self.out.push_str("; ");
    }

    /// Copies code up to `end`, or to the bracket that closes what is around it.
    fn code(&mut self, end: usize) {
        let (mut last, mut around, mut before) = (None, Vec::new(), "");
        while self.at < end {
            let to = token(self.text, self.at, last).min(end);
            let piece = &self.text[self.at..to];
            let first = piece.chars().next().unwrap_or(' ');
            match first {
                '(' | '[' | '{' => around.push(first),
                ')' | ']' | '}' if around.pop().is_none() => return,
                _ => {}
            }
            let after = &self.text[to..end];
            if first == '`' {
                self.at += 1;
                self.out.push('`');
                self.template(to);
            } else if self.kind == Kind::Svelte && first == '$' && piece[1..].starts_with(|c: char| c.is_alphabetic() || c == '_') && last != Some('.') && !RUNES.contains(&piece) && !self.plain.contains(piece) {
                let next = after.trim_start().chars().next();
                // `{ $store }`, and `{ $name: 1 }`, which is no store.
                let key = around.last() == Some(&'{') && matches!(last, Some('{' | ',')) && matches!(next, Some(',' | '}' | ':'));
                if key {
                    self.out.push_str(piece);
                }
                if before == "typeof" {
                    self.out.push_str(&piece[1..]);
                } else if next != Some(':') || !key {
                    write!(self.out, "{}({} as any)", if key { ": " } else { "" }, &piece[1..]).expect("a text takes all");
                }
                self.at = to;
            } else if self.kind == Kind::Svelte && piece == "$" && around.is_empty() && after.starts_with(':') && self.body != Body::Within {
                // `$: total = a + b` and `$: ({ a, b } = both)` declare what they set, unless the script does.
                let code = after[1..].trim_start();
                let start = to + 1 + after[1..].len() - code.len();
                let close = balanced(self.text, start + 1);
                let names = if code.starts_with("({") { &code[2..balanced(code, 2)] } else { &code[..code.find(|c| !word(c)).unwrap_or(code.len())] };
                let sets = code[names.len()..].trim_start_matches(['(', '{', '}']).trim_start().strip_prefix('=').is_some_and(|rest| !rest.starts_with(['=', '>']));
                let new = !names.is_empty() && !declared(self.text).any(|known| names.split(|c| !word(c)).any(|name| name == known));
                if code.starts_with("({") && new {
                    self.advance(start + 1);
                    self.out.push_str("let ");
                    self.code(close);
                    self.advance((close + 1).min(end));
                } else {
                    self.advance(start);
                    self.out.push_str(if sets && new { "let " } else { "$: " });
                }
            } else if self.kind == Kind::Astro && first == '<' && self.body == Body::Within && (before == "return" || last.is_none_or(|c| "([{,;=:&|?>".contains(c))) && after.starts_with(|c: char| c.is_alphabetic() || c == '>') {
                let (kept, within) = (self.open.len(), std::mem::replace(&mut self.within, true));
                self.out.push('[');
                self.tag();
                while self.open.len() > kept && self.at < self.text.len() {
                    self.step();
                }
                self.out.push(']');
                self.within = within;
                last = Some(']');
                continue;
            } else {
                if self.kind == Kind::Vue && piece == "defineExpose" && around.is_empty() && self.body != Body::Within {
                    self.out.push_str("const defineExpose = ");
                } else {
                    self.out.push_str(piece);
                }
                self.at = to;
            }
            if !first.is_whitespace() && !piece.starts_with("//") && !piece.starts_with("/*") {
                last = piece.chars().last();
                before = piece;
            }
        }
    }

    /// The rest of a template literal up to `end`, with the code in it.
    fn template(&mut self, end: usize) {
        while self.at < end {
            let next = self.text[self.at..end].find("${").map_or(end, |found| self.at + found + 2);
            self.out.push_str(&self.text[self.at..next]);
            self.at = next;
            if next < end {
                self.code(end);
            }
        }
    }
}

fn declare(inner: &mut Open, declaration: &str) {
    if !inner.end.contains('\0') {
        inner.end.push_str("\0{ ");
    }
    inner.end.push_str(declaration);
    inner.end.push(' ');
}

fn word(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '$')
}

/// The name a tag begins with.
fn named(text: &str) -> &str {
    &text[..text.find(|c: char| !(word(c) || matches!(c, '-' | '.' | ':'))).unwrap_or(text.len())]
}

/// Whether there is no code in it, only comments.
fn blank(code: &str) -> bool {
    let mut at = 0;
    while at < code.len() {
        let end = token(code, at, None);
        let piece = &code[at..end];
        if !piece.starts_with(char::is_whitespace) && !piece.starts_with("//") && !piece.starts_with("/*") {
            return false;
        }
        at = end;
    }
    true
}

/// The names `const`, `let` and `var` declare anywhere in the code.
fn declared(text: &str) -> impl Iterator<Item = &str> {
    let after = |mark: &'static str| text.match_indices(mark).filter(|(at, _)| !text[..*at].ends_with(word)).map(|(at, mark)| text[at + mark.len()..].trim_start());
    after("const ").chain(after("let ")).chain(after("var ")).flat_map(|rest| {
        let end = if rest.starts_with(['{', '[']) { balanced(rest, 1) } else { rest.find(|c| !word(c)).unwrap_or(rest.len()) };
        rest[..end].split(|c| !word(c)).filter(|name| !name.is_empty())
    })
}

/// On one line.
fn flat(code: &str) -> String {
    code.trim().replace('\n', " ")
}

/// Where the token at `at` ends: a text, comment, regular expression or word is one, and so is any other letter. `last` is the letter before it that is no space.
fn token(text: &str, at: usize, last: Option<char>) -> usize {
    let rest = &text[at..];
    let Some(first) = rest.chars().next() else { return at };
    let line = || rest.find('\n').unwrap_or(rest.len());
    let length = match first {
        '"' | '\'' => ended(&rest[..line()], first, false).unwrap_or(1),
        '`' => {
            let mut to = 1;
            loop {
                match rest[to..].find(['`', '\\', '$']).map(|found| to + found) {
                    None => break rest.len(),
                    Some(found) if rest[found..].starts_with('`') => break found + 1,
                    Some(found) if rest[found..].starts_with("${") => to = (balanced(rest, found + 2) + 1).min(rest.len()),
                    Some(found) if rest[found..].starts_with('\\') => to = found + 1 + rest[found + 1..].chars().next().map_or(0, char::len_utf8),
                    Some(found) => to = found + 1,
                }
            }
        }
        '/' if rest.starts_with("//") => line(),
        '/' if rest.starts_with("/*") => rest.find("*/").map_or(rest.len(), |end| end + 2),
        '/' if last.is_none_or(|c| "([{,;=:!&|?+-*%^~".contains(c)) => ended(&rest[..line()], '/', true).unwrap_or(1),
        c if word(c) => rest.find(|c| !word(c)).unwrap_or(rest.len()),
        c => c.len_utf8(),
    };
    at + length
}

/// Where the text or regular expression at the start of `line` ends.
fn ended(line: &str, quote: char, classes: bool) -> Option<usize> {
    let (mut escaped, mut class) = (false, false);
    for (at, c) in line.char_indices().skip(1) {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '[' if classes => class = true,
            ']' if classes => class = false,
            c if c == quote && !class => return Some(at + 1),
            _ => {}
        }
    }
    None
}

/// Where the bracket stands that closes one opened before `at`.
fn balanced(text: &str, mut at: usize) -> usize {
    let (mut depth, mut last) = (0, None);
    while at < text.len() {
        let end = token(text, at, last);
        let piece = &text[at..end];
        match piece {
            "(" | "[" | "{" => depth += 1,
            ")" | "]" | "}" if depth == 0 => return at,
            ")" | "]" | "}" => depth -= 1,
            _ => {}
        }
        if !piece.starts_with(char::is_whitespace) && !piece.starts_with("//") && !piece.starts_with("/*") {
            last = piece.chars().last();
        }
        at = end;
    }
    text.len()
}

/// Where `mark` stands outside of brackets and texts. A mark that begins with a space counts for any space.
fn outside<'a>(code: &'a str, mark: &'a str) -> impl Iterator<Item = usize> + 'a {
    let (mut at, mut depth) = (0, 0i32);
    std::iter::from_fn(move || {
        while at < code.len() {
            let here = at;
            at = token(code, at, None);
            match &code[here..at] {
                "(" | "[" | "{" => depth += 1,
                ")" | "]" | "}" => depth -= 1,
                _ => {}
            }
            let same = |code: &str| code.len() >= mark.len() && code.is_char_boundary(mark.len()) && code[..mark.len()].chars().zip(mark.chars()).all(|(one, other)| one == other || one.is_whitespace() && other == ' ');
            if depth == 0 && same(&code[here..]) {
                return Some(here);
            }
        }
        None
    })
}

/// The parts of a list.
fn split(code: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut from = 0;
    for at in outside(code, ",") {
        parts.push(&code[from..at]);
        from = at + 1;
    }
    parts.push(&code[from..]);
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    const SVELTE: &str = r#"<script lang="ts" context="module">
  export const shared = 1;
</script>
<script lang="ts">
  import { store } from './a';
  let known;
  $: doubled = value + value;
  $: known = 1;
  $: ({ a, b } = made(value));
  $: if (value) { run(); }
  const { $anchor } = selection();
  let count = $state(0);
  type S = typeof $store;
  function run() { $store.go($anchor); made({ $store, $type: 1 }); }
</script>
<svelte:head><title>{$store.title}</title></svelte:head>
{#if value === '/if}'}<b>x</b>{:else if doubled}{#each rows as { id, name }, i (id)}<li on:click={() => run(id)}>{name}</li>{:else}none{/each}{/if}</a
>
<input bind:value use:act={{ a: 1 }} class="a {doubled} b" />
{#await load(value)}wait{:then got}{got.name}{:catch error}{error}{/await}
{#snippet row(item: Item)}<Card {item} {...rest} />{/snippet}
{@render row(value)}{@html clean(value)}
<style>.a { color: red }</style>
"#;
    const VUE: &str = r#"<template>
  <my-card v-for="(item, index) in items" :key="item.id" title="run()" @click="pick(item, $event)" @close="close">
    <template #head="{ row }"><b v-if="row && index > 1">{{ format(row.name) }}</b></template>
    <img :src="item.src"><plain-html>text</plain-html>
  </my-card>
  <input :value @input="value = 1; other()">
</template>
<script setup lang="ts">
import MyCard from './MyCard.vue';
defineExpose({ close });
</script>
<style lang="scss">
.a { b { c: d } }
</style>
"#;
    const ASTRO: &str = r#"---
import Card from './Card.astro';
if (!rows) return Astro.redirect('/');
---
<!-- a comment { with } braces -->
<html lang="en">
  {rows.map((row) => <Card title={row.name} {...row}>{row.text ? <b>{show(row)}</b> : null}</Card>)}
  <Fragment set:html={render(rows)} />
  <>{done()}</>
  <script>
    start(1 < 2);
  </script>
  <p title=`a ${rows.length}`>text's</p>
</html>
"#;

    fn errors(made: &str) -> Vec<String> {
        let allocator = oxc_allocator::Allocator::default();
        let options = oxc_parser::ParseOptions { allow_return_outside_function: true, ..Default::default() };
        oxc_parser::Parser::new(&allocator, made, oxc_span::SourceType::ts()).with_options(options).parse().diagnostics.iter().map(|error| error.message.to_string()).collect()
    }

    /// What stands on each line of a component file stands on that line of the TypeScript.
    #[test]
    fn component_files_become_typescript_with_the_same_lines() {
        for (path, text, lines) in [
            (
                "a/one.svelte",
                SVELTE,
                &[
                    (2, "export const shared = 1;"),
                    (7, "let doubled = value + value;"),
                    (8, "$: known = 1;"),
                    (9, "let { a, b } = made(value);"),
                    (10, "$: if (value) { run(); }"),
                    (11, "const { $anchor } = selection();"),
                    (12, "let count = $state(0);"),
                    (13, "type S = typeof store;"),
                    (14, "(store as any).go($anchor); made({ $store: (store as any), $type: 1 });"),
                    (16, "((store as any).title);"),
                    (17, "if ( value === '/if}') {"),
                    (17, "for (const { id, name } of ( rows)) { let i: any; (id);"),
                    (17, "(() => run(id))"),
                    (19, "\"use\": act(0, { a: 1 })"),
                    (20, "const $await = ( load(value));"),
                    (21, "async function  row(item: Item) { Card({ \"item\": (item), ...(rest), }); }"),
                    (22, "( row(value)); ( clean(value));"),
                ][..],
            ),
            (
                "a/two.vue",
                VUE,
                &[
                    (2, "MyCard({ }); for (const item of (items)) { let index: any;"),
                    (2, "(($event: any) => { pick(item, $event) })"),
                    (2, "\"close\": (close)"),
                    (3, "( format(row.name) );"),
                    (4, "PlainHtml({ });"),
                    (6, "\"value\": (value)"),
                    (6, "value = 1; other()"),
                    (8, "return defineExpose; }"),
                    (10, "const defineExpose = ({ close });"),
                ],
            ),
            (
                "a/[slug].astro",
                ASTRO,
                &[(3, "return Astro.redirect('/');"), (7, "rows.map((row) => [Card({ \"title\": (row.name), ...(row), })"), (7, "show(row)"), (8, "(render(rows))"), (9, "done()"), (11, "start(1 < 2);"), (13, "(`a ${rows.length}`)")],
            ),
        ] {
            let made = typescript(path, text).unwrap();
            assert_eq!((errors(&made), made.split('\n').count()), (Vec::new(), text.split('\n').count()), "{made}");
            for (line, want) in lines {
                assert!(made.lines().nth(line - 1).unwrap().contains(want), "{path}:{line} has no {want}: {made}");
            }
            assert!(!made.contains("text") || path.ends_with("astro"), "{made}");
            // A file that is being written ends anywhere.
            for (at, _) in text.char_indices() {
                typescript(path, &text[..at]);
            }
        }
        assert_eq!(typescript("a.ts", "let a;"), None);
        assert_eq!(["a/my-card.vue", "+page.svelte", "a/[slug].astro", "a/[...].astro"].map(|path| name(path).unwrap()), ["MyCard", "Page", "Slug", "Component"]);
    }

    /// Prints what the files of a folder become (`COMPONENTS=<folder>`), for looking at.
    #[test]
    #[ignore]
    fn shown() {
        let (mut files, mut bad) = (0, 0);
        let mut folders = vec![std::path::PathBuf::from(std::env::var("COMPONENTS").unwrap())];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    folders.extend(Some(path).filter(|path| !path.ends_with("node_modules")));
                    continue;
                }
                let (Some(name), Ok(text)) = (path.to_str(), std::fs::read_to_string(&path)) else { continue };
                let Some(made) = typescript(name, &text) else { continue };
                files += 1;
                let (lines, errors) = (|text: &str| text.bytes().filter(|byte| *byte == b'\n').count(), errors(&made));
                if lines(&text) != lines(&made) || !errors.is_empty() {
                    bad += 1;
                    println!("BAD {name} lines {} {} errors {errors:?}", lines(&text), lines(&made));
                }
                if std::env::var("SHOW").is_ok_and(|show| name.ends_with(&show)) {
                    println!("{made}");
                }
            }
        }
        println!("{files} files, {bad} bad");
    }
}
