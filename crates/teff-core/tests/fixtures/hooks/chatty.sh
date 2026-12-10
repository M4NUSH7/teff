#!/bin/sh
i=0
while [ $i -lt 2000 ]; do
  printf '%01000d\n' 0 >&2
  i=$((i + 1))
done
printf '%s' '{"decision":"deny","reason":"chatty"}'
