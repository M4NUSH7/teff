import sys

sys.dont_write_bytecode = True
import stages


def stage(number, call, want):
    got = call()
    if got != want:
        raise SystemExit(f"stage {number}: {call.__doc__} should give {want!r}, got {got!r}")


def parse_mixed():
    r"parse('a=1\n\nb=x=y\nc=3')"
    return stages.parse("a=1\n\nb=x=y\nc=3")


def normalise_unsorted():
    "normalise([('B ', ' 2'), ('a', '1'), ('C', '3')])"
    return stages.normalise([("B ", " 2"), ("a", "1"), ("C", "3")])


def summarise_third():
    "summarise([('a', '1'), ('b', '2'), ('c', '2')])"
    return stages.summarise([("a", "1"), ("b", "2"), ("c", "2")])


def summarise_round_up():
    "summarise([('a', '0.126')])"
    return stages.summarise([("a", "0.126")])


stage(1, parse_mixed, [("a", "1"), ("b", "x=y"), ("c", "3")])
stage(2, normalise_unsorted, [("a", "1"), ("b", "2"), ("c", "3")])
stage(3, summarise_third, {"count": 3, "mean": 1.67})
stage(3, summarise_round_up, {"count": 1, "mean": 0.13})
