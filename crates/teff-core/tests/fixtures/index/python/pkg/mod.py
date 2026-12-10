def greet(name):
    return f"hi {name}"


class Session:
    def refresh(self):
        return greet("x")
