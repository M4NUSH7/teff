# Each tier: (name, upper bound in units or None, price per unit above the previous bound).
TIERS = [("basic", 100, 0.50), ("plus", 500, 0.40), ("bulk", None, 0.30)]


def price(units):
    total = 0.0
    low = 0
    last_tier = TIERS[0][0]
    for name, high, rate in TIERS:
        if units <= low:
            break
        top = units if high is None else min(units, high)
        total += (top - low) * rate
        last_tier = name
        low = top
    return round(total, 2), last_tier
