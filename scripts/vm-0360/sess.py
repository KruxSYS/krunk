import sqlite3, sys
c = sqlite3.connect(sys.argv[1])
print('user_version', c.execute('pragma user_version').fetchone()[0])
print(c.execute("select value from kv where key='session'").fetchone()[0][:500])
