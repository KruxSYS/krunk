"""Krunk 0.36.0 VM check: the session-history tables of a profile's browser.db (read from a copy:
the running Krunk holds it). python dbq.py <browser.db> [substring to look for in tab_history]"""
import os, shutil, sqlite3, sys, tempfile
src = sys.argv[1]; d = tempfile.mkdtemp()
for suf in ('', '-wal', '-shm'):
    if os.path.exists(src + suf):
        shutil.copy(src + suf, os.path.join(d, 'b.db' + suf))
c = sqlite3.connect(os.path.join(d, 'b.db'))
for t in ('tab_history', 'closed_tabs', 'closed_windows'):
    print(t, 'rows:', c.execute('select count(*) from ' + t).fetchone()[0])
for hid, data in c.execute('select hid, data from tab_history'):
    import json
    h = json.loads(data)
    print('  ', hid, 'current', h['currentIndex'], [e['url'].split('/')[-1] for e in h['entries']])
if len(sys.argv) > 2:
    needle = sys.argv[2]
    hits = [r[0] for r in c.execute('select hid from tab_history where data like ?', ('%' + needle + '%',))]
    print('rows mentioning', repr(needle), ':', len(hits))
    s = c.execute("select value from kv where key='session'").fetchone()
    print('session mentions it:', bool(s and needle in s[0]))
print('user_version', c.execute('pragma user_version').fetchone()[0])
