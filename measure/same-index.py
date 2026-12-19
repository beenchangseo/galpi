# 두 색인 파일의 표가 줄까지 같은지 본다. 답을 바꾸지 않아야 하는 수정(속도만 고친 것) 앞뒤의 실행 파일로 같은 저장소를 따로 색인한 뒤 돌린다.
# 사용: python3 -I measure/same-index.py <a.sqlite> <b.sqlite>     같으면 0, 다르면 1 로 끝난다
# 색인하는 프로세스가 끝난 뒤의 파일을 준다. 돌고 있는 서버의 색인은 아직 파일에 합쳐지지 않은 줄이 있을 수 있다.
# 두 파일의 저장 형식 번호(meta 의 format)가 다르면 그 줄은 견주지 않고, 견주지 않았다고 알린다. 번호만 올린 실행 파일의 앞뒤를 견줄 때다.
# A column only one file has (binaries before and after a column was added) is not compared; it counts as a difference unless every row holds NULL there.
import sqlite3
import sys

a, b = (sqlite3.connect(f'file:{path}?mode=ro', uri=True) for path in sys.argv[1:3])
names = "SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name"
tables = [row[0] for row in a.execute(names)]
assert tables == [row[0] for row in b.execute(names)], '표의 이름이 다르다'
formats = [db.execute("SELECT value FROM meta WHERE key = 'format'").fetchone()[0] for db in (a, b)]
# meta 의 instance 는 색인을 만들 때마다 새로 뽑는 값이다.
skipped = {'instance'} | ({'format'} if formats[0] != formats[1] else set())
differ = 0
alone = []
for table in tables:
    columns = [[row[1] for row in db.execute(f'PRAGMA table_info({table})')] for db in (a, b)]
    both = [column for column in columns[0] if column in columns[1]]
    for db, mine, other in ((a, columns[0], columns[1]), (b, columns[1], columns[0])):
        for column in (column for column in mine if column not in other):
            filled = db.execute(f'SELECT COUNT(*) FROM {table} WHERE {column} IS NOT NULL').fetchone()[0]
            alone.append(f'{table}.{column} 은 한쪽에만 있고 NULL 이 아닌 줄 {filled}')
            differ += bool(filled)
    rows = [sorted(repr(row) for row in db.execute(f'SELECT {", ".join(both)} FROM {table}') if not (table == 'meta' and row[0] in skipped)) for db in (a, b)]
    if rows[0] != rows[1]:
        differ += 1
        print(f'{table}: {len(rows[0])}줄 대 {len(rows[1])}줄, 앞에만 {len(set(rows[0]) - set(rows[1]))}줄, 뒤에만 {len(set(rows[1]) - set(rows[0]))}줄')
note = [f'(저장 형식 {formats[0]} 대 {formats[1]}, 그 줄은 견주지 않음)'] if 'format' in skipped else []
note += [f'({line})' for line in alone]
print('같다' if not differ else f'표 {differ}개가 다르다', *note, {table: a.execute(f'SELECT COUNT(*) FROM {table}').fetchone()[0] for table in tables})
sys.exit(bool(differ))
