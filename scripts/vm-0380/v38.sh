#!/usr/bin/env bash
# Runs one phase of scripts/vm-0380/sync.ps1 on the VM desktop and pulls its screenshot.
#   v38.sh push | [KRUNK_B=1] v38.sh PHASE [ARG]   (KRUNK_B: the second device's profile)
set -euo pipefail
S=/work/projects/extra/browser/src
EV=/work/projects/extra/browser/.pipeline/evidence-0.38.0/vm
mkdir -p "$EV"
if [ "$1" = push ]; then "$S/scripts/vm.sh" put "$S/scripts/vm-0380/sync.ps1" C:/pipeline/krunk/vm-0380-sync.ps1; exit; fi
w=$(mktemp --suffix=.ps1)
arg=${2:-}; arg=${arg//\'/\'\'}
pre=""; [ -n "${KRUNK_B:-}" ] && pre="\$env:KRUNK_P = 'C:\\pipeline\\krunk\\p0380b'; "
printf "%s& C:\\\\pipeline\\\\krunk\\\\vm-0380-sync.ps1 -Phase '%s' -Arg '%s'\n" "$pre" "$1" "$arg" > "$w"
"$S/scripts/vm.sh" ps1 "$w"; rm -f "$w"
case $1 in shot) n="v0380-shot-$arg" ;; stats) "$S/scripts/vm.sh" get C:/pipeline/krunk/shots/v0380-stats.csv "$EV/stats.csv" >/dev/null && cat "$EV/stats.csv"; exit 0 ;; text|log|type|stop) exit 0 ;; *) n="v0380-$1" ;; esac
"$S/scripts/vm.sh" get "C:/pipeline/krunk/shots/$n.png" "$EV/$n.png" >/dev/null 2>&1 && echo "$EV/$n.png"
