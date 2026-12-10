fn remove(conn: &Conn, id: u32) {
    conn.execute("DELETE FROM t WHERE id=?1", [id]).unwrap();
}
