#!/bin/sh
echo first-marker >&2
i=0
while [ $i -lt 2000 ]; do
  printf '%01000d\n' 0 >&2
  i=$((i + 1))
done
echo 'last words' >&2
exit 3
