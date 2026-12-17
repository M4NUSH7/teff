#!/bin/sh
# Fake rtk for the shell tool tests: the argument after "rewrite" picks the behaviour.
[ "$1" = rewrite ] || exit 9
[ "$2" = -- ] && shift
case "$2" in
  rtk-0) echo "echo REWRITTEN-0"; exit 0 ;;
  rtk-1) exit 1 ;;
  rtk-2) exit 2 ;;
  rtk-3) echo "echo REWRITTEN-3"; exit 3 ;;
  rtk-garbage) echo "??garbage??"; exit 42 ;;
  rtk-empty) exit 0 ;;
esac
exit 9
