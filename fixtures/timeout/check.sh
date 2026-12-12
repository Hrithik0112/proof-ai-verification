#!/bin/sh
/bin/sleep 60 &
child=$!
printf 'child_pid=%s\n' "$child"
wait "$child"
