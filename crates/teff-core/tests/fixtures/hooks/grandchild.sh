#!/bin/sh
sleep 60 &
echo $! > "$TEFF_PROJECT_ROOT/grandchild.pid"
sleep 60
