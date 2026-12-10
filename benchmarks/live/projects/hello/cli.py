import sys
from greeting import greet


def main(args):
    return greet(args[0] if args else 'world')


if __name__ == '__main__':
    print(main(sys.argv[1:]))
