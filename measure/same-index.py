# Checks that the tables of two index files are equal down to the rows. Run after indexing the same repository separately with the binaries before and after a change that must not change answers (a speed-only fix).
# Usage: python3 -I measure/same-index.py <a.sqlite> <b.sqlite>     exits with 0 if equal, 1 if not
# Give the files after the indexing process has ended. A running server's index may have rows not yet merged into the file.
# If the storage format numbers of the two files (format in meta) differ, that row is not compared, and it reports that it was not compared. This is for comparing binaries before and after a change that only bumped the number.
# A column only one file has (binaries before and after a column was added) is not compared; it counts as a difference unless every row holds NULL there.
import sqlite3
import sys

a, b = (sqlite3.connect(f'file:{path}?mode=ro', uri=True) for path in sys.argv[1:3])
names = "SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name"
tables = [row[0] for row in a.execute(names)]
assert tables == [row[0] for row in b.execute(names)], '표의 이름이 다르다'
formats = [db.execute("SELECT value FROM meta WHERE key = 'format'").fetchone()[0] for db in (a, b)]
# instance in meta is a value drawn anew every time an index is made.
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
