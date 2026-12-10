const id = process.argv[2];
db.query(`SELECT * FROM t WHERE id=${id}`);
