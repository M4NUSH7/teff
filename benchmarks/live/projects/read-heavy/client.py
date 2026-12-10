from catalog import session_ttl


def expiry(start):
    return start + session_ttl()
