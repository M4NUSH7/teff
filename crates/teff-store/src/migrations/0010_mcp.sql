-- 07-mcp/01: the description each MCP tool had when a call to it was approved and ran.
CREATE TABLE mcp_pins (
  server TEXT NOT NULL,
  tool TEXT NOT NULL,
  sha256 TEXT NOT NULL,
  description TEXT NOT NULL,
  approved_at INTEGER NOT NULL,
  PRIMARY KEY (server, tool)
);
