const id = process.argv[2];
db.query("SELECT * FROM t WHERE id=$1", [id]);
