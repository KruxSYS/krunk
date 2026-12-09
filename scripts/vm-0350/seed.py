"""Krunk 0.35.0 VM harness: seed a profile's history for the frecency check, with the same
formula as core::frecency (10 samples, link weight 50, 30-day half-life, x max(visit_count, n)).
python seed.py <browser.db>
- oldsite.example: 200 visits, all 240-250 days ago ("Old site, many visits")
- dailysite.example: one visit a day for the last 7 days ("Daily site this week")"""
import math
import sqlite3
import sys
import time

DAY = 86_400_000
now = int(time.time() * 1000)
lam = math.log(2) / 30.0
db = sqlite3.connect(sys.argv[1])


def add(url, title, stamps):
    db.execute("insert or ignore into urls(url,title,visit_count,last_visit) values (?,?,0,0)", (url, title))
    uid = db.execute("select id from urls where url=?", (url,)).fetchone()[0]
    for ts in stamps:
        db.execute("insert into visits(url_id,ts,device,vtype,interesting) values (?,?,'',0,0)", (uid, ts))
    rows = [r[0] for r in db.execute("select ts from visits where url_id=? order by ts desc", (uid,))]
    n = len(rows)
    sample = rows[:10]
    ref = sample[0] / DAY
    s = sum(50 * math.exp(-lam * (ref - ts / DAY)) for ts in sample)
    f = ref + math.log(s / len(sample) * max(n, len(sample))) / lam
    db.execute("update urls set visit_count=?, last_visit=?, frecency=? where id=?", (n, rows[0], f, uid))


add("https://oldsite.example/", "Old site, many visits", [now - 240 * DAY - i * 3_000_000 for i in range(200)])
add("https://dailysite.example/", "Daily site this week", [now - d * DAY - 3_600_000 for d in range(7)])
db.commit()
print("seeded", db.execute("select url, visit_count, round(frecency,1) from urls where url like '%site.example/'").fetchall())
