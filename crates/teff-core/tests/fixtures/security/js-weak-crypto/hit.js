const crypto = require("crypto");
const h = crypto.createHash("md5").update(data).digest("hex");
const c = crypto.createCipheriv("des", key, iv);
