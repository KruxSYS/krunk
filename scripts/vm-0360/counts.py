"""Krunk VM check: history and session counts of a profile (read from a copy). python counts.py <browser.db>"""
import json, os, shutil, sqlite3, sys, tempfile
src = sys.argv[1]; d = tempfile.mkdtemp()
for suf in ('', '-wal', '-shm'):
    if os.path.exists(src + suf):
        shutil.copy(src + suf, os.path.join(d, 'b.db' + suf))
c = sqlite3.connect(os.path.join(d, 'b.db'))
s = json.loads(c.execute("select value from kv where key='session'").fetchone()[0])
tabs = sum(len(w['tabs']) for w in s.get('windows', [])) or len(s.get('tabs', []))
print('visits', c.execute('select count(*) from visits').fetchone()[0], '| pages', c.execute('select count(*) from urls').fetchone()[0],
      '| session windows', len(s.get('windows', [])), 'tabs', tabs, '| schema', c.execute('pragma user_version').fetchone()[0])
