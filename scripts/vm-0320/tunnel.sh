#!/bin/bash
# (Re)opens the CDP tunnel 127.0.0.1:19870 -> VM 9222. Only real ssh processes are killed (pgrep -f
# would match the agent running this harness too).
for p in $(pgrep -x ssh || true); do
  tr '\0' ' ' < "/proc/$p/cmdline" 2>/dev/null | grep -q -- '-L 19870:127.0.0.1:9222' && kill "$p" 2>/dev/null
done
ssh -f -N -o ExitOnForwardFailure=yes -L 19870:127.0.0.1:9222 windows </dev/null >/dev/null 2>&1
for _ in $(seq 40); do curl -s -m 2 http://127.0.0.1:19870/json/version >/dev/null && exit 0; sleep 1; done
echo "!! no CDP"; exit 1
