"""Krunk 0.28.0 harness (copied for 0.31.0) (VM): edits a profile's settings before start.
python setprof.py <browser.db> show | key=jsonvalue ... (dotted keys, e.g. protection.level="strict")
0.31.0: the argument `vpnrow` adds a placeholder VPN profile row (the toolbar's VPN button only
needs a profile in the list; its blob is never opened unless Connect is pressed)."""
import json
import sqlite3
import sys

db = sqlite3.connect(sys.argv[1])
row = db.execute("select value from kv where key='settings'").fetchone()
s = json.loads(row[0]) if row else {}
if sys.argv[2] == "show":
    keys = sys.argv[3:] or list(s)
    for k in keys:
        print(k, "=", json.dumps(s.get(k))[:300])
    sys.exit()
for kv in sys.argv[2:]:
    if kv == "vpnrow":
        db.execute("insert or replace into vpn_profiles(id,name,kind,server,needs_credentials,created_ms,blob,has_credentials)"
                   " values('vmtest','VM test','openvpn','vpn.example.test',0,0,x'00',0)")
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
