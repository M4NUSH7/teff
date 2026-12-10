const crypto = require("crypto");
const h = crypto.createHash("sha256").update(data).digest("hex");
const c = crypto.createCipheriv("aes-256-gcm", key, iv);
