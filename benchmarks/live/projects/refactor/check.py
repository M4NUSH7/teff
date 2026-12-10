from pathlib import Path
import names
from cli import label
from mail import subject

assert names.format_name('Ada', 'Lake') == 'Ada Lake'
assert names.format_name('', 'Lake') == 'Lake'
assert label('Ada', 'Lake') == 'Ada Lake'
assert subject('Ada', 'Lake') == 'Hello Ada Lake'
old = 'display' + '_name'
for file in ['names.py', 'cli.py', 'mail.py']:
    assert old not in Path(file).read_text()
