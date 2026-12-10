import catalog
from client import expiry

assert catalog.session_ttl() == 900
assert expiry(100) == 1000
for index in range(65):
    assert getattr(catalog, f'entry_{index:02d}')() == (f'catalogue entry {index}', index)
