// 저장소의 빌드 파일에 적힌 라이브러리 좌표를 글로 읽어 그 jar 를 Maven Central 에서 받는다. 받은 폴더를 TRUTH_JAVA_JARS 로 truth-java.sh 에 준다.
// 사용: node measure/truth-java/jars.mjs <저장소 폴더> <jar 를 둘 폴더>
//   쓰는 것: <jar 폴더>/<group>_<artifact>-<version>.jar, <jar 폴더>/coordinates.tsv(좌표마다 받았는지와 받지 못한 까닭), 표준 오류에 요약
// 빌드 도구를 돌리지 않고 빌드 파일을 실행하지도 않는다. 그래서 읽는 것은 저장소에 글자로 적힌 좌표뿐이다.
//   - pom.xml: <dependency> 의 groupId, artifactId, version. version 이 ${이름} 이면 저장소의 pom 들이 <properties> 에 적은 값으로 바꾼다.
//     <build>, <reporting> 안의 것(플러그인의 의존성)은 읽지 않는다.
//   - build.gradle, build.gradle.kts: 따옴표 안의 "group:artifact:version". 버전이 없는 "group:artifact" 는 group 에 점이 있을 때만 좌표로 본다. $이름 은 같은 저장소의 `이름 = "값"` 줄에서 찾는다. classpath 줄(빌드 플러그인)은 읽지 않는다.
//   - gradle/*.versions.toml: [libraries] 의 module 과 version, version.ref([versions] 의 이름).
// 읽지 않는 것: 부모 pom 이나 BOM 이 정한 버전, 범위로 적은 버전, 좌표에 딸린 다른 jar(전이 의존성), classifier 나 type 이 붙은 것, 저장소 자신의 모듈.
//   ponytail: 직접 의존성이 껍데기 jar 면(junit-jupiter, spring-boot-starter-*) 클래스는 오지 않는다. 그 몫이 크면 좌표를 손으로 적은 목록을 따로 둔다.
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

// 이름 → 값. pom 의 <properties>, gradle 의 `이름 = "값"`, 카탈로그의 [versions].
const names = new Map();
const own = new Set(); // 저장소 자신의 모듈(artifactId)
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

// 좌표(group:artifact) → 버전들, 또는 받지 않는 까닭.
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
