import os
from pathlib import Path

answer = Path(os.environ['TEFF_BENCH_ANSWER_FILE']).read_text(encoding='utf-8')
assert '110.00' in answer, 'the answer must give the total 110.00'
assert 'plus' in answer.lower(), 'the answer must name the plus tier'
assert Path('rates.py').read_text(encoding='utf-8').startswith('# Each tier:')
assert sorted(p.name for p in Path('.').iterdir() if p.name not in {'.git', '__pycache__'}) == ['check.py', 'rates.py']
