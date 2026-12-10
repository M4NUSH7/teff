import sys

sys.dont_write_bytecode = True
try:
    import inventory as inv
except ModuleNotFoundError:
    raise SystemExit("inventory.py is missing: create it as described in SPEC.md")

HEADER = "sku,name,qty,unit_cost\n"


def fail(message):
    raise SystemExit("check failed: " + message)


def expect(label, got, want):
    if got != want:
        fail(f"{label}: expected {want!r}, got {got!r}")


def raises(label, exc, needle, fn, *args):
    try:
        fn(*args)
    except exc as error:
        if needle not in str(error):
            fail(f"{label}: message {str(error)!r} lacks {needle!r}")
        return
    except Exception as error:
        fail(f"{label}: raised {type(error).__name__} instead of {exc.__name__}")
    fail(f"{label}: nothing was raised")


items = inv.parse_csv(HEADER + "a-1, Widget ,10,12.5\n\n   \nb-2,Gadget,3,4.99\n")
expect("parse_csv rows", items, [inv.Item("a-1", "Widget", 10, 12.5), inv.Item("b-2", "Gadget", 3, 4.99)])
raises("bad header", ValueError, "line 1", inv.parse_csv, "sku,name\n")
raises("bad qty", ValueError, "line 2", inv.parse_csv, HEADER + "a-1,Widget,ten,1\n")
raises("blank lines count", ValueError, "line 4", inv.parse_csv, HEADER + "\na-1,Widget,1,1\nb-2,Gadget,-1,1\n")
raises("field count", ValueError, "line 2", inv.parse_csv, HEADER + "a-1,Widget,1\n")
raises("empty name", ValueError, "line 2", inv.parse_csv, HEADER + "a-1, ,1,1\n")
raises("bad cost", ValueError, "line 2", inv.parse_csv, HEADER + "a-1,Widget,1,-0.5\n")

stock = inv.Stock()
first = inv.Item("a-1", "Widget", 10, 12.5)
stock.add(first)
stock.add(inv.Item("b-2", "Gadget", 3, 4.99))
stock.add(inv.Item("a-1", "Renamed", 5, 13.0))
expect("merged item", stock.get("a-1"), inv.Item("a-1", "Widget", 15, 13.0))
expect("caller item untouched", first, inv.Item("a-1", "Widget", 10, 12.5))
expect("get returns a copy", stock.get("b-2") is stock.get("b-2"), False)
raises("negative add", ValueError, "", stock.add, inv.Item("z-9", "Bad", -1, 1.0))
raises("unknown get", KeyError, "", stock.get, "nope")
raises("unknown remove", KeyError, "", stock.remove, "nope", 1)
raises("short remove", ValueError, "", stock.remove, "b-2", 4)
raises("zero remove", ValueError, "", stock.remove, "b-2", 0)
stock.remove("b-2", 3)
expect("sku stays at zero", stock.get("b-2").qty, 0)
expect("skus", stock.skus(), ["a-1", "b-2"])
expect("value", stock.value(), 195.0)
expect("low", stock.low(1), ["b-2"])
expect("low is strict", stock.low(15), ["b-2"])
expect("low sorted", stock.low(16), ["a-1", "b-2"])

expect("reorder", inv.reorder_plan(stock, {"b-2": 5, "a-1": 15, "c-3": 2, "a-0": 0}), [("b-2", 5), ("c-3", 2)])

full = inv.Stock()
for item in (inv.Item("c-3", "Extra long product name", 1, 0.5), inv.Item("a-1", "Widget", 10, 12.5), inv.Item("b-2", "Gadget", 3, 4.99)):
    full.add(item)
want = "\n".join([
    "SKU     NAME            QTY     VALUE",
    "a-1     Widget           10    125.00",
    "b-2     Gadget            3     14.97",
    "c-3     Extra long pr     1      0.50",
    "TOTAL                    14    140.47",
])
expect("report", inv.report(full), want)
expect("empty report", inv.report(inv.Stock()), "SKU     NAME            QTY     VALUE\nTOTAL                     0      0.00")
