from pathlib import Path

text = Path('README.md').read_text()
assert 'Default port: 8080' in text
assert 'Health endpoint: GET /health' in text
assert '3000' not in text and '/status' not in text
assert 'Run the service behind your own reverse proxy.' in text
assert Path('server.py').read_text() == "PORT = 8080\nHEALTH_PATH = '/health'\n"
