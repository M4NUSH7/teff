def lookup(cur, uid):
    cur.execute("SELECT * FROM t WHERE id=%s", (uid,))
