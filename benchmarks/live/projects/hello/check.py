from pathlib import Path
from greeting import greet
from cli import main

assert greet('world') == 'Hello, world.'
assert greet('Ada', excited=True) == 'Hello, Ada!'
assert greet('Ada', excited=False) == 'Hello, Ada.'
assert main([]) == 'Hello, world.'
assert main(['Ada']) == 'Hello, Ada.'
assert main(['Ada', '--excited']) == 'Hello, Ada!'
assert not Path('build-note.txt').exists()
