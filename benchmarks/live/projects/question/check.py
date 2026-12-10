import os
from pathlib import Path

answer = Path(os.environ['TEFF_BENCH_ANSWER_FILE']).read_text(encoding='utf-8')
assert 'Port 8080; GET /health' in answer
assert Path('settings.py').read_text() == "PORT = 8080\nHEALTH_PATH = '/health'\n"
assert sorted(p.name for p in Path('.').iterdir() if p.name not in {'.git', '__pycache__'}) == ['check.py', 'settings.py']
