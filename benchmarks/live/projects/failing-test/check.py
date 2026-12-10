from totals import total

assert total(100, 0.1) == 110
assert total(19.95, 0.075) == 21.45
assert total(0, 0.2) == 0
assert total(25, 0) == 25
