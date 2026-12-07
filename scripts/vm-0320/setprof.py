"""Krunk 0.32.0 harness (VM): edits a profile's settings before start (from 0.28.0/0.31.1).
python setprof.py <browser.db> show [keys] | key=jsonvalue ... (dotted keys, e.g. appearance.preset="sunset")
`bmseed` puts a folder with three bookmarks ("Work"), an empty folder ("Recipes") and 20 bookmarks on
the bookmarks bar (a bookmark needs a 16-byte guid: trigger bookmarks_need_guid)."""
import json
import sqlite3
import sys
import time

db = sqlite3.connect(sys.argv[1])
row = db.execute("select value from kv where key='settings'").fetchone()
s = json.loads(row[0]) if row else {}
if sys.argv[2] == "show":
    keys = sys.argv[3:] or list(s)
    for k in keys:
        o = s
        for p in k.split("."):
            o = o.get(p) if isinstance(o, dict) else None
        print(k, "=", json.dumps(o)[:300])
    sys.exit()
now = int(time.time() * 1000)


def add(parent, folder, title, url, pos):
    cur = db.execute("insert into bookmarks(parent,is_folder,title,url,position,added,guid,modified)"
                     " values(?,?,?,?,?,?,randomblob(16),?)", (parent, folder, title, url, pos, now, now))
    return cur.lastrowid


for kv in sys.argv[2:]:
    if kv == "bmseed":
        work = add(1, 1, "Work", None, 0)
        for i, t in enumerate(["Mail", "Calendar", "Docs"]):
            add(work, 0, t, "http://127.0.0.1:18120/b.html?" + t.lower(), i)
        add(1, 0, "News", "http://127.0.0.1:18120/a.html?news", 1)
        add(1, 1, "Recipes", None, 2)
        for i in range(20):
            add(1, 0, "Saved page %d" % (i + 1), "http://127.0.0.1:18120/c.html?%d" % i, 3 + i)
        continue
    k, v = kv.split("=", 1)
    parts = k.split(".")
    o = s
    for p in parts[:-1]:
        o = o.setdefault(p, {})
    # PowerShell 5.1 drops the quotes of `key="text"` on its way to a native program: a value
    # that isn't JSON is taken as a string.
    try:
        o[parts[-1]] = json.loads(v)
    except ValueError:
        o[parts[-1]] = v
db.execute("insert or replace into kv(key,value) values('settings',?)", (json.dumps(s),))
db.commit()
print("ok")
