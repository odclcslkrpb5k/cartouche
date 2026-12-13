#!/usr/bin/env bash
# M0b item 5: idle re-baseline (plan §10). Run on a quiet host; prints DONE when finished.
#   RUNS=30 CORPUS=/path/with/real.jpg,real-prog.jpg ./m0b-idle.sh OUTDIR
# Refuses to start unless the CPU is >= 85% idle over a 2 s sample (FORCE=1 overrides): the load
# average lags by minutes, the /proc/stat sample does not.
set -euo pipefail
cd "$(dirname "$0")"
out=${1:?outdir}; mkdir -p "$out"
runs=${RUNS:-30}; corpus=${CORPUS:?CORPUS dir with real.jpg and real-prog.jpg}
X=$PWD/target/release/spike-x11 G=$PWD/gtk/target/release/spike-gtk P=$PWD/target/release/spike-probe
D=$PWD/target/release/spike-decode F=$PWD/fixtures H="--hold-ms 250"
for b in "$X" "$G" "$P" "$D"; do [ -x "$b" ] || { echo "missing $b" >&2; exit 1; }; done
for f in "$corpus/real.jpg" "$corpus/real-prog.jpg" "$F/photo-12mp.jpg"; do [ -f "$f" ] || { echo "missing $f" >&2; exit 1; }; done

idle_pct() {
  read -r _ a b c d e f g _ < /proc/stat; t1=$((a+b+c+d+e+f+g)); i1=$((d+e))
  sleep 2
  read -r _ a b c d e f g _ < /proc/stat; t2=$((a+b+c+d+e+f+g)); i2=$((d+e))
  echo $(( 100 * (i2 - i1) / (t2 - t1) ))
}
host_state() {
  echo "== $1 $(date -Is)"; uptime
  echo "idle_pct_2s=$(idle_pct)"
  echo "governor=$(cat /sys/devices/system/cpu/cpu0/cpufreq/scaling_governor)"
  echo "freq_khz=$(cat /sys/devices/system/cpu/cpu*/cpufreq/scaling_cur_freq | tr '\n' ' ')"
  for z in /sys/class/thermal/thermal_zone*; do printf '%s=%s ' "$(cat $z/type)" "$(cat $z/temp)"; done; echo
  top -b -n 1 -o %CPU | sed -n '8,12p'
}
host_state start | tee "$out/host.txt"
idle=$(grep -o 'idle_pct_2s=[0-9]*' "$out/host.txt" | cut -d= -f2)
if [ "$idle" -lt 85 ] && [ "${FORCE:-0}" != 1 ]; then echo "host only ${idle}% idle; refusing (FORCE=1 overrides)" >&2; exit 2; fi
t_start=$(date +%s)

# 1. Main run: probe on, interleaved.
mkdir -p "$out/dump"
"$P" --runs "$runs" --dump "$out/dump" --expect "$F/floor-1280x853.bgra" 1280 853 \
  --config "floor-shmbg|$X --variant shmbg --raw $F/floor-1280x853.bgra 1280 853 $H" \
  --config "floor-gtk-cairo|env GSK_RENDERER=cairo $G --raw $F/floor-1280x853.bgra 1280 853 $H" \
  --config "png1080|$X --variant shmbg --image $F/png-1080p.png $H" \
  --config "12mp|$X --variant shmbg --image $F/photo-12mp.jpg $H" \
  --config "12mp-orient6|$X --variant shmbg --image $F/photo-12mp-orient6.jpg $H" \
  --config "24mp|$X --variant shmbg --image $F/photo-24mp.jpg $H" \
  --config "real-adobergb|$X --variant shmbg --image $corpus/real.jpg $H" \
  --config "real-prog|$X --variant shmbg --image $corpus/real-prog.jpg $H" \
  > "$out/probe.txt" 2>&1

# 2. Overhead control: same app, probe not grabbing (app timeline only).
"$P" --no-grab --runs $(( runs / 2 )) \
  --config "png1080|$X --variant shmbg --image $F/png-1080p.png $H" \
  --config "12mp|$X --variant shmbg --image $F/photo-12mp.jpg $H" \
  > "$out/nograb.txt" 2>&1

# 3. Decode wall clock, shipping profile, idle.
"$D" --runs 15 --only auto+lanczos3 "$F/png-1080p.png" "$F/photo-12mp.jpg" "$F/photo-24mp.jpg" \
  "$corpus/real.jpg" "$corpus/real-prog.jpg" > "$out/decode.txt" 2>&1

host_state end >> "$out/host.txt"
echo "DONE in $(( $(date +%s) - t_start )) s"
