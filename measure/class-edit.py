"""What a tool does after a much-used class gets a new member: how long its processes work, how many files wait (galpi), when the member is in its index, and how long answers take meanwhile.

Usage: python3 -I measure/class-edit.py <output folder> <repository>...
  CORPUS (.corpus) holds the repositories. GALPI, GALPI_BASE, CODEGRAPH and SPANNERCG are the paths of the tools; those not set are left out. ROUNDS (1) is how often each edit is made.
Servers, questions and environment are those of perf.mjs. Run nothing else meanwhile. An index that takes more than 12 GB or 10 minutes is stopped."""
import glob, json, os, shutil, signal, sqlite3, statistics, subprocess, sys, time

# Repository: file, line to add the member after, the member, its name, a much-called symbol and its file.
EDITS = {
    'outline': ('app/models/base/Model.ts', 'export default abstract class Model {', '\n  zzNewMember(): this { return this; }\n', 'zzNewMember', 'pathToUrl', 'server/mcp/util.ts'),
    'vscode': ('src/vs/base/common/lifecycle.ts', 'export class DisposableStore implements IDisposable {', '\n\tzzNewMember(): this { return this; }\n', 'zzNewMember', 'toDisposable', 'src/vs/base/common/lifecycle.ts'),
    'py-home-assistant': ('homeassistant/core.py', 'class StateMachine:', '\n    def zz_new_member(self):\n        return self\n', 'zz_new_member', 'async_set', 'homeassistant/core.py'),
    'java-netty': ('buffer/src/main/java/io/netty/buffer/ByteBuf.java', 'public abstract class ByteBuf implements ReferenceCounted, Comparable<ByteBuf>, ByteBufConvertible {', '\n    public int zzNewMember() { return 1; }\n', 'zzNewMember', 'cached', 'common/src/main/java/io/netty/util/AsciiString.java'),
    'go-prometheus': ('model/labels/matcher.go', '\tre *FastRegexMatcher\n}\n', '\nfunc (m *Matcher) ZzNewMember() int { return 1 }\n', 'ZzNewMember', 'MustNewMatcher', 'model/labels/matcher.go'),
    'rust-rust-analyzer': ('crates/hir/src/lib.rs', 'impl Module {', '\n    pub fn zz_new_member(&self) -> u32 { 1 }\n', 'zz_new_member', 'check_relevance', 'crates/ide-completion/src/render.rs'),
}


def table():
    """Every process: parent, memory in KB, processor time in seconds."""
    rows = {}
    for line in subprocess.run(['ps', '-axo', 'pid=,ppid=,rss=,time='], capture_output=True, text=True).stdout.splitlines():
        pid, ppid, rss, spent = line.split()
        rows[int(pid)] = (int(ppid), int(rss), sum(float(x) * 60 ** i for i, x in enumerate(reversed(spent.replace('-', ':').split(':')))))
    return rows


def family(rows, roots):
    got = {root for root in roots if root in rows}
    while more := {pid for pid, (parent, *_) in rows.items() if parent in got} - got:
        got |= more
    return got


class Tool:
    def __init__(self, name, binary, out, repo):
        self.name, self.binary, self.ours = name, binary, name.startswith('galpi')
        self.copy, self.home, self.db = f'{out}/{name}/{repo}', f'{out}/home/{name}', f'{out}/{name}/{repo}.sqlite'
        self.server, self.asked = None, 0
        self.clear()
        os.makedirs(self.home)
        os.makedirs(os.path.dirname(self.copy), exist_ok=True)
        corpus = os.path.abspath(os.environ.get('CORPUS', '.corpus'))
        if subprocess.run(['cp', '-Rc', f'{corpus}/{repo}', self.copy], stderr=subprocess.DEVNULL).returncode:
            subprocess.run(['cp', '-R', f'{corpus}/{repo}', self.copy], check=True)
        self.env = {**os.environ, 'HOME': self.home, 'DO_NOT_TRACK': '1', 'CODEGRAPH_TELEMETRY': '0', 'CODEGRAPH_NO_UPDATE_CHECK': '1', 'SPANNERCG_NO_UPDATE_CHECK': '1', 'SPANNERCG_MCP_TOOLS': 'explore,callers,search'}

    def clear(self):
        for path in (self.copy, self.home):
            shutil.rmtree(path, ignore_errors=True)
        for end in ('', '-wal', '-shm'):
            if os.path.exists(self.db + end):
                os.remove(self.db + end)

    def index(self):
        command = {'codegraph': ['init', '-y', self.copy], 'spannercg': ['index', '-q', self.copy]}.get(self.name, ['index', '--root', self.copy, '--db', self.db])
        started, peak = time.perf_counter(), 0
        run = subprocess.Popen([self.binary, *command], cwd=self.copy, env=self.env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
        while run.poll() is None:
            rows = table()
            peak = max(peak, sum(rows[pid][1] for pid in family(rows, [run.pid])) / 1048576)
            if peak > 12 or time.perf_counter() - started > 600:
                os.killpg(run.pid, signal.SIGKILL)
                raise RuntimeError(f'index stopped at {peak:.1f} GB after {time.perf_counter() - started:.0f} s')
            time.sleep(.25)
        if run.returncode:
            raise RuntimeError(f'index ended with {run.returncode}')
        return time.perf_counter() - started, peak

    def ask(self, method, params):
        self.asked += 1
        self.server.stdin.write(json.dumps({'jsonrpc': '2.0', 'id': self.asked, 'method': method, 'params': params}) + '\n')
        self.server.stdin.flush()
        while line := self.server.stdout.readline():
            message = json.loads(line)
            if message.get('id') == self.asked and 'method' not in message:
                return message
        raise RuntimeError('the server closed its output')

    def serve(self):
        command = ['serve', '--root', self.copy, '--db', self.db] if self.ours else ['serve', '--mcp']
        self.server = subprocess.Popen([self.binary, *command], cwd=self.copy, env=self.env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, bufsize=1, start_new_session=True)
        self.ask('initialize', {'protocolVersion': '2025-11-25', 'capabilities': {}, 'clientInfo': {'name': 'measure', 'version': '0'}})
        self.server.stdin.write('{"jsonrpc":"2.0","method":"notifications/initialized"}\n')
        self.server.stdin.flush()

    def daemons(self):
        """The processes CodeGraph and SpannerCG leave behind their servers."""
        found = []
        for path in [f'{self.copy}/.codegraph/daemon.pid', *glob.glob(f'{self.home}/.spannercg/run/*/daemon.pid')]:
            try:
                found.append(json.load(open(path))['pid'])
            except (OSError, ValueError, KeyError):
                pass
        return found

    def spent(self):
        rows = table()
        return sum(rows[pid][2] for pid in family(rows, [self.server.pid, *self.daemons()]))

    def callers(self, name, file):
        """How long an answer takes in ms, and how many callers it names."""
        call = ('find_symbol', {'name': name, 'file': file, 'limit': 50, 'snippets': False}) if self.ours else (f'{self.name}_callers', {'symbol': name, 'file': file, 'limit': 50})
        started = time.perf_counter()
        answer = self.ask('tools/call', {'name': call[0], 'arguments': call[1]})
        took = (time.perf_counter() - started) * 1000
        lines = '\n'.join(part.get('text', '') for part in (answer.get('result') or {}).get('content', [])).splitlines()
        return took, next((line for line in lines if line.startswith('callers')), 'callers: none') if self.ours else f"{sum(line.startswith('- ') for line in lines)} callers shown"

    def stored(self, sql, *values):
        try:
            db = sqlite3.connect(f'file:{self.db if self.ours else f"{self.copy}/.{self.name}/{self.name}.db"}?mode=ro', uri=True, timeout=.05)
            try:
                return db.execute(sql, values).fetchone()[0]
            finally:
                db.close()
        except sqlite3.Error:
            return None

    def rest(self, member=None, there=None, least=5, quiet=2, cap=240):
        """Waits until the processes rest: the last moment of work, when the index has the member (or no longer), and the most files that waited."""
        started, last, busy, seen, waited = time.perf_counter(), self.spent(), 0, None, 0
        while True:
            now, spent = time.perf_counter() - started, self.spent()
            busy, last = now if spent - last >= .02 else busy, spent
            if member and seen is None and (count := self.stored(f"SELECT count(*) FROM {'symbol' if self.ours else 'nodes'} WHERE name = ?", member)) is not None and (count > 0) is there:
                seen = now
            if self.ours:
                waited = max(waited, self.stored('SELECT count(*) FROM stale') or 0)
            if now > least and now - busy > quiet or now > cap:
                return busy, seen, waited
            time.sleep(.08)

    def stop(self):
        daemons = self.daemons()
        if self.server:
            try:
                os.killpg(self.server.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        for pid in daemons:
            try:
                os.kill(pid, signal.SIGTERM)
                time.sleep(1)
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass


def measure(tool, repo):
    file, after, new, member, name, name_file = EDITS[repo]
    took, peak = tool.index()
    print(f'{repo} {tool.name}: first index {took:.1f} s, {peak:.1f} GB', flush=True)
    tool.serve()
    tool.callers(name, name_file)
    tool.rest(cap=120)
    still = [tool.callers(name, name_file) for _ in range(10)]
    print(f'  at rest: {name} in {statistics.median(ms for ms, _ in still):.1f} ms, {still[-1][1]}', flush=True)
    path = f'{tool.copy}/{file}'
    before = open(path).read()
    assert before.count(after), f'{file} has changed'
    edits = [('member added', before.replace(after, after + new, 1), True), ('member removed', before, False)]
    worked = {}
    for what, text, there in edits * int(os.environ.get('ROUNDS', 1)):
        open(path, 'w').write(text)
        busy, seen, waited = tool.rest(member, there)
        worked[what] = max(busy, seen or 0)
        print(f"  {what}: works until {busy:.1f} s, in the index after {'?' if seen is None else round(seen, 2)} s{f', {waited} files waited' if tool.ours else ''}", flush=True)
    # Answering takes processor time too, so this asks for as long as the tool worked when nobody asked.
    for what, text, _ in edits:
        open(path, 'w').write(text)
        started, answers = time.perf_counter(), []
        while not answers or time.perf_counter() - started < worked[what]:
            answers.append(tool.callers(name, name_file)[0])
            time.sleep(.05)
        print(f'  {what}, asked for {worked[what]:.1f} s: {len(answers)} answers, median {statistics.median(answers):.1f} ms, slowest {max(answers):.0f} ms', flush=True)
        tool.rest()


out = os.path.abspath(sys.argv[1])
for repo in sys.argv[2:]:
    for name in ('galpi', 'galpi-base', 'codegraph', 'spannercg'):
        if binary := os.environ.get(name.upper().replace('-', '_')):
            tool = Tool(name, os.path.abspath(binary), out, repo)
            try:
                measure(tool, repo)
            except RuntimeError as error:
                print(f'{repo} {name}: {error}', flush=True)
            finally:
                tool.stop()
                tool.clear()
