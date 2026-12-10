import sys
from pathlib import Path

sys.dont_write_bytecode = True

EXPECTED = {
    "m1.py": "TIMEOUT = 60\n\n\ndef wait():\n    return TIMEOUT\n",
    "m2.py": 'def load_config():\n    return {"mode": "fast"}\n\n\nCONFIG = load_config()\n',
    "m3.py": 'def pad(text, width=12):\n    return text.ljust(width)\n\n\nLABEL = pad("id")\n',
    "m4.py": 'ENABLED = True\n\n\ndef status():\n    return "on" if ENABLED else "off"\n',
    "m5.py": 'GREETING = "welcome"\n\n\ndef banner():\n    return GREETING + "!"\n',
    "m6.py": "RETRIES = 5\n\n\ndef attempts():\n    return list(range(RETRIES))\n",
    "m7.py": "def surface(w, h):\n    return w * h\n\n\nSIZE = surface(3, 4)\n",
    "m8.py": "def scale(x, factor=3):\n    return x * factor\n\n\nRESULT = scale(5)\n",
}
CHANGES = [
    "1. m1.py: set TIMEOUT to 60.",
    "2. m2.py: rename the function load to load_config, including its one use.",
    "3. m3.py: change the default of width in pad from 8 to 12.",
    "4. m4.py: set ENABLED to True.",
    "5. m5.py: change the GREETING string from \"hello\" to \"welcome\".",
    "6. m6.py: set RETRIES to 5.",
    "7. m7.py: rename the function area to surface, including its one use.",
    "8. m8.py: change the default of factor in scale from 2 to 3.",
]

for name, want in EXPECTED.items():
    got = Path(name).read_text(encoding="utf-8").replace("\r\n", "\n")
    if got != want:
        raise SystemExit(f"{name} is wrong: expected {want!r}, got {got!r}")
changes = Path("CHANGES.md").read_text(encoding="utf-8").replace("\r\n", "\n")
if changes != "\n".join(CHANGES) + "\n":
    raise SystemExit("CHANGES.md was edited")
names = sorted(p.name for p in Path(".").iterdir() if p.name not in {".git", "__pycache__"})
if names != sorted(["CHANGES.md", "check.py", *EXPECTED]):
    raise SystemExit(f"unexpected files in the folder: {names}")
