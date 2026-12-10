def parse(text):
    rows = []
    for line in text.splitlines():
        line = line.strip()
        if not line:
            continue
        key, value = line.split("=")[:2]
        rows.append((key, value))
    return rows


def normalise(rows):
    cleaned = [(key.strip().lower(), value.strip()) for key, value in rows]
    return sorted(cleaned, key=lambda row: row[0], reverse=True)


def summarise(rows):
    values = [float(value) for _, value in rows]
    mean = sum(values) / len(values)
    return {"count": len(values), "mean": int(mean * 100) / 100}


def run(text):
    return summarise(normalise(parse(text)))
