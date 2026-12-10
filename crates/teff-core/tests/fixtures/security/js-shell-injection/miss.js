const { exec, execFile } = require("child_process");
const dir = process.argv[2];
execFile("ls", [dir]);
exec("ls -l");
