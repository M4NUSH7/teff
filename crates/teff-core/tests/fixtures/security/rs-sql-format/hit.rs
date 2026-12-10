fn remove(conn: &Conn, id: u32) {
    conn.execute(&format!("DELETE FROM t WHERE id={id}"), []).unwrap();
}
