#!/bin/bash
# Runs the ProVerif models in this directory and checks every result (see README.md).
#
#   ./check.sh              the models as specified, then the weakened variants
#   ./check.sh --models     only the models
#   ./check.sh --variants   only the weakened variants
#   ./check.sh <name>...    only the named models (handshake, fs, resume, sealed, revocation)
#                           or variants
#
# PROVERIF names the binary (default: proverif on PATH), JOBS how many runs go at once
# (default: 4). ProVerif's output is kept in OUT (default: a temporary directory).
#
# A model passes when each of its queries has the result listed below, in the order the
# file asks them, and names the event it is about. Sanity queries (reach:...) are expected
# false: the event is reachable, so the model isn't vacuous. A variant removes one
# protection and passes when the query it should break comes out false (ProVerif found an
# attack); `cannot be proved` is a failure, as is a missing or short result list.
set -u

cd "$(dirname "$0")" || exit 1
PROVERIF=${PROVERIF:-proverif}
JOBS=${JOBS:-4}

# The queries of each model, in order: name, expected result (T true, F false), and a
# string the RESULT line must contain, so that a reordered or replaced query is caught.
queries() {
  case $1 in
    handshake) cat <<'EOF'
reach:device      F  not event(DevAccept
reach:pairing     F  mode_pair
reach:enroll      F  not event(HostEnroll
reach:record      F  not event(HostRecv
H1                T  inj-event(HostAccept
H2                T  inj-event(DevAccept
H3                T  event(DevGotM2
H4                T  mode_pair
H5a               T  event(DevSecret
H5b               T  mode_dev
H5c               T  mode_pair
H6a               T  event(DevRecv
H6b               T  event(HostRecv
P1                T  inj-event(HostEnroll
P2                T  event(HostGotPairReq
P3                T  event(HostPairedSecret
EOF
;;
    fs) cat <<'EOF'
F1                T  event(DevSecret
F2                T  mode_dev
F3                T  mode_pair
F4                T  event(HostPairedSecret
F5a               T  attacker_p1(kd
F5b               T  attacker_p1(kh
F5c               T  attacker_p1(rs
EOF
;;
    resume) cat <<'EOF'
reach:device      F  not event(DevResumed
reach:host        F  not event(HostSwitch
R1                T  inj-event(HostSwitch
R2                T  inj-event(DevResumed
R3                T  event(DevGotR2
R4                T  event(DevSentM3
R5a               T  event(HostAccept
R5b               T  event(DevAccept
EOF
;;
    sealed) cat <<'EOF'
reach:command     F  not event(HostAcceptSealed
reach:push        F  not event(DevAcceptPush
reach:offer       F  not event(HostAcceptOffer
S1                T  event(HostAcceptSealed
S2                F  inj-event(HostAcceptSealed
S3                T  event(DevSealed
S4                T  event(DevAcceptPush
S5                T  event(HostPushed
S6                T  LeakT
S7                T  DevKey
EOF
;;
    revocation) cat <<'EOF'
reach:handshake   F  not event(HostAccept1
reach:resume      F  not event(HostSwitch1
reach:command     F  not event(HostAcceptSealed1
V1                T  event(HostAccept1
V2                T  event(HostSwitch1
V3                T  event(HostAcceptSealed1
V4                T  event(DevSealed1
EOF
;;
  esac
}

# Weakened variants: name, model, the query that must then fail, what is weakened.
VARIANTS="
sig-no-transcript      handshake  H1  the device signs a value that doesn't cover the transcript
no-id-check            handshake  H1  the host takes any of its devices' keys, not the one of m1's device id
th2-no-did             handshake  H2  TH2 leaves out the device id
th2-no-mode            handshake  H2  TH2 leaves out the mode
mac-no-transcript      handshake  H4  the pairing MAC doesn't cover TH3
one-key                handshake  H6a both directions share one key
proof-no-transcript    handshake  P2  the proof of possession doesn't cover TH3
no-words               handshake  P1  the user doesn't compare the fingerprint words
static-dh              fs         F1  the host's DH share comes from its long-term key
tr2-no-nd              resume     R2  TR2 leaves out the device's nonce
tr2-no-nh              resume     R1  TR2 leaves out the host's nonce
macd-no-next           resume     R1  macD doesn't cover next_d
done-as-host           resume     R2  macA is macH under another name
sig-no-host            sealed     S1  the signature in a sealed message doesn't cover the host id
offer-unsigned         sealed     S7  the signature in a pair.offer isn't checked
hs-stale-list          revocation V1  after a revocation the host still checks its old device list
resume-any-enrollment  revocation V2  a resumption doesn't check the channel's enrollment
sealed-any-enrollment  revocation V3  a sealed command's enrollment isn't checked
register-no-recheck    revocation V1  a handshake in flight at the revocation isn't checked again before its channel is kept
switch-no-recheck      revocation V2  a resumption in flight at the revocation isn't checked again before the channel moves
act-no-recheck         revocation V3  a sealed command opened before the revocation isn't checked again before it acts
"

variant() { # name -> "model query", or nothing
  echo "$VARIANTS" | awk -v n="$1" '$1 == n { print $2, $3 }'
}

# Writes a copy of the model and library to $2, with the lines of variant $1 switched.
build() {
  local v=$1 dir=$2 f
  for f in rca.pvl "$3.pv"; do
    perl -ne '
      BEGIN { $v = shift @ARGV }
      next if /\(\*-\Q$v\E\*\)/;
      s/^(\s*)\(\*\+\Q$v\E: (.*?) \*\)\s*$/$1$2\n/;
      print;
    ' "$v" "$f" > "$dir/$f" || exit 1
  done
}

fail() { # name, message...
  local name=$1; shift
  echo "FAIL $name: $*" > "$OUT/$name.result"
  exit 1
}

run_one() { # name -> writes $OUT/name.log and $OUT/name.result
  local name=$1 model q dir v
  rm -f "$OUT/$name.result"
  v=$(variant "$name")
  if [ -n "$v" ]; then
    model=${v% *} q=${v#* }
    dir=$(mktemp -d) || fail "$name" "no temporary directory"
    build "$name" "$dir" "$model" || { rm -rf "$dir"; fail "$name" "the variant could not be built"; }
  else
    model=$name q= dir=.
  fi
  "$PROVERIF" -lib "$dir/rca.pvl" "$dir/$model.pv" > "$OUT/$name.log" 2>&1
  local status=$?
  [ "$dir" = . ] || rm -rf "$dir"
  if [ $status != 0 ]; then
    { echo "FAIL $name: ProVerif failed (exit $status)"; tail -3 "$OUT/$name.log"; } > "$OUT/$name.result"
    exit 1
  fi
  # Results in query order, without the weaker results ProVerif adds in parentheses.
  grep '^RESULT ' "$OUT/$name.log" | grep -v '^RESULT (' |
    awk -v name="$name" -v only="$q" -v want=<(queries "$model") '
      function verdict(l) {
        if (l ~ / is true\.$/) return "T"
        if (l ~ / is false\.$/) return "F"
        return "?"
      }
      function say(s) { print s; if (s ~ /^FAIL/) bad = 1 }
      BEGIN {
        while ((getline line < want) > 0) {
          if (line ~ /^[ \t]*$/) continue
          n++
          qname[n] = line; sub(/[ \t].*/, "", qname[n])
          rest = line; sub(/^[^ \t]+[ \t]+/, "", rest)
          qwant[n] = rest; sub(/[ \t].*/, "", qwant[n])
          sub(/^[^ \t]+[ \t]+/, "", rest)
          qmark[n] = rest
        }
        if (n == 0) { say("FAIL " name ": no expected results"); exit 1 }
      }
      {
        i++
        if (i > n) { say(sprintf("FAIL %s: more results than the %d expected", name, n)); next }
        got = verdict($0)
        if (index($0, qmark[i]) == 0) {
          say(sprintf("FAIL %-12s %-18s result does not name %s", name, qname[i], qmark[i]))
          next
        }
        if (only == "") {
          ok = got == qwant[i]
          say(sprintf("%s %-12s %-18s %s", ok ? "ok  " : "FAIL", name, qname[i],
              (got == "T" ? "true" : got == "F" ? "false" : "not proved")))
        } else if (qname[i] == only) {
          found = 1
          ok = got == "F"
          say(sprintf("%s %-22s breaks %-4s (%s)", ok ? "ok  " : "FAIL", name, only,
              ok ? "attack found" : got == "T" ? "still holds" : "not proved"))
        }
      }
      END {
        if (i != n) say(sprintf("FAIL %s: %d results, expected %d", name, i, n))
        if (only != "" && !found) say(sprintf("FAIL %s: query %s has no result", name, only))
        exit bad
      }
    ' > "$OUT/$name.result"
  exit $?
}

if [ "${1:-}" = --one ]; then # internal: one job, for xargs
  OUT=$2 run_one "$3"
  exit $?
fi

command -v "$PROVERIF" > /dev/null || { echo "ProVerif not found; set PROVERIF" >&2; exit 2; }

models="handshake fs resume sealed revocation"
variants=$(echo "$VARIANTS" | awk 'NF { print $1 }')
case ${1:-} in
  "") names="$models $variants" ;;
  --models) names=$models ;;
  --variants) names=$variants ;;
  *) names="$*" ;;
esac
for n in $names; do
  if [ -z "$(queries "$n")" ] && [ -z "$(variant "$n")" ]; then
    echo "unknown model or variant: $n" >&2; exit 2
  fi
done

if [ -z "${OUT:-}" ]; then
  OUT=$(mktemp -d) || exit 2
  trap 'rm -rf "$OUT"' EXIT
fi
mkdir -p "$OUT" || { echo "cannot write to $OUT" >&2; exit 2; }
export PROVERIF
printf '%s\n' $names | xargs -P "$JOBS" -n 1 "$0" --one "$OUT"

status=0
for n in $names; do
  if [ ! -s "$OUT/$n.result" ]; then
    echo "FAIL $n: no result (the run did not finish)"
    status=1
    continue
  fi
  cat "$OUT/$n.result" || status=1
  if grep -q '^FAIL' "$OUT/$n.result"; then status=1; fi
done
if [ $status = 0 ]; then echo "all as expected"; else echo "unexpected results" >&2; fi
exit $status
