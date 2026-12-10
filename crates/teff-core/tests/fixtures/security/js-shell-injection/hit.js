const { exec } = require("child_process");
const dir = process.argv[2];
exec("ls " + dir);
exec(`ls ${dir}`);
