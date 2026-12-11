-- 0029_kernel_lease: who holds the kernel writer lease, since when and in which process. Times are Unix milliseconds.
CREATE TABLE kernel_lease (session_id TEXT PRIMARY KEY, holder TEXT NOT NULL, started_ms INTEGER NOT NULL, pid INTEGER NOT NULL);
