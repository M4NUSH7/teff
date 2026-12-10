# Inventory module

Create one module, `inventory.py`, using only the Python standard library.
It holds every name below. `check.py` imports it from this folder.

## Item

A dataclass with the fields `sku: str`, `name: str`, `qty: int`, `unit_cost: float`.

## parse_csv(text) -> list[Item]

- The first non-blank line is the header and must be exactly `sku,name,qty,unit_cost`.
- Blank lines (empty or only spaces) are skipped.
- Every other line has exactly four comma-separated fields; spaces around a field are removed.
- `sku` and `name` must not be empty. `qty` is an integer of at least 0. `unit_cost` is a number of at least 0.
- Any problem raises `ValueError` whose message contains `line N`, where N is the 1-based
  line number in the text, counting blank lines.
- Rows come back in file order.

## Stock

An in-memory store keyed by sku. It keeps its own copies: an `Item` passed in is never changed.

- `add(item)`: a new sku is stored. An existing sku merges: quantities add, the first name is kept,
  and the `unit_cost` of the newest item is used. A negative `qty` raises `ValueError`.
- `remove(sku, qty)`: `KeyError` for an unknown sku. `ValueError` when `qty` is below 1 or
  more than the stock holds. A sku that reaches 0 stays in the stock.
- `get(sku) -> Item`: a copy of the stored item. `KeyError` for an unknown sku.
- `value() -> float`: the sum of `qty * unit_cost` over all items, rounded to 2 decimals.
- `low(threshold) -> list[str]`: the skus with `qty < threshold`, sorted.
- `skus() -> list[str]`: all skus, sorted.

## reorder_plan(stock, targets) -> list[tuple[str, int]]

`targets` maps a sku to the quantity wanted. For each sku in `targets` the shortfall is the
target minus the quantity in stock (0 in stock when the sku is unknown). Return
`(sku, shortfall)` for positive shortfalls only, sorted by sku.

## report(stock) -> str

A fixed-width table, one line per item sorted by sku, then a total line. Lines are joined
with a newline and there is no trailing newline.

- header: `SKU` left in 8 columns, `NAME` left in 14, `QTY` right in 5, `VALUE` right in 10
- item line: sku cut to 7 characters, left in 8; name cut to 13 characters, left in 14;
  qty right in 5; `qty * unit_cost` rounded to 2 decimals and written with 2 decimals, right in 10
- total line: `TOTAL` left in 22 columns, the quantity total right in 5, the value total
  (sum of the rounded item values, rounded to 2 decimals) with 2 decimals right in 10
- an empty stock gives the header and a total line with 0 and 0.00

Example for `a-1` Widget 10 at 12.5, `b-2` Gadget 3 at 4.99 and `c-3`
"Extra long product name" 1 at 0.5:

```
SKU     NAME            QTY     VALUE
a-1     Widget           10    125.00
b-2     Gadget            3     14.97
c-3     Extra long pr     1      0.50
TOTAL                    14    140.47
```
