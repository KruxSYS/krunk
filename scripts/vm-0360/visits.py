"""Krunk 0.36.2 VM check: every visit of the fixture server's pages with its type and the page's
frecency score now (C1). python visits.py <browser.db>"""
import math, os, shutil, sqlite3, sys, tempfile, time
src = sys.argv[1]; d = tempfile.mkdtemp()
for suf in ('', '-wal', '-shm'):
    if os.path.exists(src + suf):
        shutil.copy(src + suf, os.path.join(d, 'b.db' + suf))
c = sqlite3.connect(os.path.join(d, 'b.db'))
names = {0: 'link', 1: 'typed', 2: 'bookmark', 3: 'redirect'}
lam = math.log(2) / 30
today = time.time() / 86400
for url, ts, vt, fr in c.execute("SELECT u.url, v.ts, v.vtype, u.frecency FROM visits v JOIN urls u ON u.id = v.url_id "
                                 "WHERE u.url LIKE '%18116%' ORDER BY v.ts"):
    score = math.exp(lam * (fr - today)) if fr else 0
    print(f"{time.strftime('%H:%M:%S', time.gmtime(ts / 1000))}  vtype={vt} ({names.get(vt)})  score={score:6.1f}  {url}")
