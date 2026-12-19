// Reads the library coordinates written in a repository's build files as text and downloads those jars from Maven Central. The download folder is given to truth-java.sh as TRUTH_JAVA_JARS.
// Usage: node measure/truth-java/jars.mjs <repository folder> <folder for the jars>
//   Writes: <jar folder>/<group>_<artifact>-<version>.jar, <jar folder>/coordinates.tsv (per coordinate, whether it was downloaded and why not), a summary on standard error
// Runs no build tool and executes no build file. So it reads only coordinates written as text in the repository.
//     - pom.xml: groupId, artifactId and version of <dependency>. A version of ${name} is replaced with the value the repository's poms write in <properties>.
//         Entries inside <build> and <reporting> (plugin dependencies) are not read.
//     - build.gradle, build.gradle.kts: "group:artifact:version" in quotes. "group:artifact" without a version counts as a coordinate only when group has a dot. $name is looked up in a `name = "value"` line of the same repository. classpath lines (build plugins) are not read.
//     - gradle/*.versions.toml: module and version, version.ref (a name in [versions]) in [libraries].
// Not read: versions set by a parent pom or BOM, versions written as ranges, other jars attached to a coordinate (transitive dependencies), entries with a classifier or type, and the repository's own modules.
//     ponytail: when a direct dependency is an empty aggregate jar (junit-jupiter, spring-boot-starter-*), no classes come. If that share grows large, keep a separate hand-written list of coordinates.
import fs from 'node:fs';
import path from 'node:path';

const [repo, out] = process.argv.slice(2);
if (!out) {
    console.error('사용: node jars.mjs <저장소 폴더> <jar 를 둘 폴더>');
    process.exit(2);
}

const builds = [];
(function walk(dir) {
    for (const entry of fs.readdirSync(dir, { withFileTypes: true }).sort((a, b) => (a.name < b.name ? -1 : 1))) {
        if (entry.name.startsWith('.')) continue;
        const at = path.join(dir, entry.name);
        if (entry.isDirectory()) walk(at);
        else if (entry.isFile() && /^(pom\.xml|.*\.gradle(\.kts)?|.*\.versions\.toml|gradle\.properties)$/.test(entry.name)) builds.push(at);
    }
})(repo);

const texts = builds.map((file) => [file, fs.readFileSync(file, 'utf8')]);
const tag = (block, name) => block.match(new RegExp(`<${name}>\\s*([^<]*?)\\s*</${name}>`))?.[1];
const strip = (xml) => xml.replace(/<!--[\s\S]*?-->/g, '');

// name → value. pom <properties>, gradle `name = "value"`, catalog [versions].
const names = new Map();
const own = new Set(); // the repository's own modules (artifactId)
for (const [file, text] of texts) {
    if (file.endsWith('pom.xml')) {
        const xml = strip(text);
        for (const props of xml.matchAll(/<properties>([\s\S]*?)<\/properties>/g)) {
            for (const [, name, value] of props[1].matchAll(/<([\w.-]+)>\s*([^<]*?)\s*<\/\1>/g)) if (!names.has(name)) names.set(name, value);
        }
        const head = xml.replace(/<(parent|dependencies|dependencyManagement|build|profiles|reporting)>[\s\S]*?<\/\1>/g, '');
        if (tag(head, 'artifactId')) own.add(tag(head, 'artifactId'));
    } else {
        const versions = file.endsWith('.toml') ? (text.split(/^\[versions\]\s*$/m)[1] ?? '').split(/^\[/m)[0] : text;
        for (const [, name, value] of versions.matchAll(/^\s*(?:def\s+|val\s+|ext\.)?([\w.-]+)\s*=\s*["']([^"'$]+)["']\s*$/gm)) if (!names.has(name)) names.set(name, value);
    }
}
const literal = (version) => {
    const filled = version?.replace(/\$\{?([\w.-]+)\}?/g, (whole, name) => names.get(name) ?? whole);
    return filled && /^[\w.+-]+$/.test(filled) ? filled : null;
};

// coordinate (group:artifact) → versions, or the reason not to download.
const found = new Map();
const add = (group, artifact, version, skip) => {
    if (!group || !artifact || group.includes('$') || artifact.includes('$')) return;
    const key = `${group}:${artifact}`;
    const at = found.get(key) ?? found.set(key, { versions: new Set(), why: new Set() }).get(key);
    if (own.has(artifact) || version === '${project.version}') at.why.add('저장소 자신의 모듈');
    else if (skip) at.why.add(skip);
    else if (literal(version)) at.versions.add(literal(version));
    else at.why.add(version ? `버전을 읽지 못함(${version})` : '버전이 저장소에 적혀 있지 않음');
};
for (const [file, text] of texts) {
    if (file.endsWith('pom.xml')) {
        const xml = strip(text).replace(/<(build|reporting)>[\s\S]*?<\/\1>/g, '');
        for (const [, block] of xml.matchAll(/<dependency>([\s\S]*?)<\/dependency>/g)) {
            const type = tag(block, 'type');
            const skip = tag(block, 'classifier') ? 'classifier 가 붙음' : type && type !== 'jar' ? `type ${type}` : null;
            add(tag(block, 'groupId'), tag(block, 'artifactId'), tag(block, 'version'), skip);
        }
    } else if (file.endsWith('.toml')) {
        const libraries = (text.split(/^\[libraries\]\s*$/m)[1] ?? '').split(/^\[/m)[0];
        for (const line of libraries.split('\n')) {
            const module = line.match(/module\s*=\s*"([^":]+):([^":]+)"/) ?? line.match(/group\s*=\s*"([^"]+)"\s*,\s*name\s*=\s*"([^"]+)"/);
            const whole = line.match(/=\s*"([^":]+):([^":]+):([^":]+)"/);
            if (whole) add(whole[1], whole[2], whole[3]);
            else if (module) {
                const ref = line.match(/version\.ref\s*=\s*"([^"]+)"/)?.[1];
                add(module[1], module[2], ref ? names.get(ref) : line.match(/version\s*=\s*"([^"]+)"/)?.[1]);
            }
        }
    } else if (!file.endsWith('.properties')) {
        for (const line of text.split('\n')) {
            if (/^\s*classpath\b/.test(line)) continue;
            for (const [, group, artifact, version] of line.matchAll(/["']([A-Za-z][\w.-]*):([\w.-]+)(?::([^"':@]+))?(?:@\w+)?["']/g)) {
                if (version || group.includes('.')) add(group, artifact, version);
            }
        }
    }
}

fs.mkdirSync(out, { recursive: true });
const rows = [];
let jars = 0;
let bytes = 0;
for (const key of [...found.keys()].sort()) {
    const [group, artifact] = key.split(':');
    const { versions, why } = found.get(key);
    if (!versions.size) rows.push(`${key}\t\t${[...why].sort().join(', ')}`);
    for (const version of [...versions].sort()) {
        const file = path.join(out, `${group}_${artifact}-${version}.jar`);
        let state = '있음';
        if (!fs.existsSync(file)) {
            const got = await fetch(`https://repo1.maven.org/maven2/${group.replaceAll('.', '/')}/${artifact}/${version}/${artifact}-${version}.jar`);
            state = got.ok ? '받음' : `받지 못함(HTTP ${got.status})`;
            if (got.ok) fs.writeFileSync(file, Buffer.from(await got.arrayBuffer()));
        }
        if (fs.existsSync(file)) {
            jars++;
            bytes += fs.statSync(file).size;
        }
        rows.push(`${key}\t${version}\t${state}`);
    }
}
fs.writeFileSync(path.join(out, 'coordinates.tsv'), rows.join('\n') + '\n');
const without = rows.filter((row) => row.split('\t')[1] === '').length;
const failed = rows.filter((row) => row.includes('받지 못함')).length;
console.error(`${path.basename(path.resolve(repo))}: 빌드 파일 ${builds.length}개, 좌표 ${found.size}개, jar ${jars}개(${(bytes / 1e6).toFixed(1)}MB), 받지 않은 좌표 ${without}개, 받지 못한 jar ${failed}개`);
