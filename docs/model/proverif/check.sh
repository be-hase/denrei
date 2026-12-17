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
# file asks them, and ProVerif's result reads as that very query. The comparison is of the
# formula as ProVerif prints it, so it catches a query that was renamed, reordered, weakened
# or replaced, but not a name that means something else than it reads: a constant where a
# variable is expected, or a predicate of the model's own with the name of a built-in one. Sanity queries (reach:...)
# are expected false: the event is reachable, so the model isn't vacuous. A variant removes
# one protection and passes when the query it should break comes out false (ProVerif found
# an attack); `cannot be proved` is a failure, as is a missing or short result list, a run
# that didn't finish, and a result left over from an earlier run.
set -u

cd "$(dirname "$0")" || exit 1
PROVERIF=${PROVERIF:-proverif}
JOBS=${JOBS:-4}

# The queries of each model, in order: name, expected result (T true, F false), and the
# query itself as ProVerif prints it, with the spaces taken out and the numbers it adds to
# variable names removed. The whole formula is compared, so a query that is reordered,
# changed or replaced by another is caught, however it is numbered.
queries() {
  case $1 in
    handshake) cat <<'EOF'
reach:device      F  notevent(DevAccept(pkH,did,mode_dev,th3,kd,kh,ch,rs))
reach:pairing     F  notevent(DevAccept(pkH,did,mode_pair,th3,kd,kh,ch,rs))
reach:enroll      F  notevent(HostEnroll(pkH,pkD,bpk,th3))
reach:record      F  notevent(HostRecv(pkH,did,mode_dev,ch,sq,ak,p))
H1                T  inj-event(HostAccept(pkH,did,mode_dev,th3,kd,kh,ch,rs))==>inj-event(DevSentM3(pkH,did,mode_dev,th3,kd,kh,ch,rs))||event(LeakDev(did))
H2                T  inj-event(DevAccept(pkH,did,md,th3,kd,kh,ch,rs))==>inj-event(HostAccept(pkH,did,md,th3,kd,kh,ch,rs))||event(LeakHost(pkH))
H3                T  event(DevGotM2(pkH,did,md,th2))==>event(HostSentM2(pkH,did,md,th2))||event(LeakHost(pkH))
H4                T  inj-event(HostAccept(pkH,did,mode_pair,th3,kd,kh,ch,rs))==>inj-event(DevSentM3(pkH,did,mode_pair,th3,kd,kh,ch,rs))||(event(HostTicket(th3,t))&&event(LeakT(t)))
H5a               T  event(DevSecret(pkH,did,md,m))&&attacker(m)==>event(LeakHost(pkH))
H5b               T  event(HostSecret(pkH,did,mode_dev,th3,m))&&attacker(m)==>event(LeakDev(did))
H5c               T  event(HostSecret(pkH,did,mode_pair,th3,m))&&attacker(m)==>event(HostTicket(th3,t))&&event(LeakT(t))
H6a               T  event(DevRecv(pkH,did,md,ch,sq,ak,p))==>event(HostSent(pkH,did,md,ch,sq,ak,p))||event(LeakHost(pkH))
H6b               T  event(HostRecv(pkH,did,mode_dev,ch,sq,ak,p))==>event(DevSent(pkH,did,mode_dev,ch,sq,ak,p))||event(LeakDev(did))
P1                T  inj-event(HostEnroll(pkH,pkD,bpk,th3))==>inj-event(DevPairReq(pkH,pkD,bpk,th3))
P2                T  event(HostGotPairReq(pkH,pkD,bpk,th3))&&event(DevKey(pkD))==>event(DevPairReq(pkH,pkD,bpk,th3))||event(LeakDev(id(pkD)))
P3                T  not(event(HostPairedSecret(pkH,th3,dk))&&attacker(dk))
EOF
;;
    fs) cat <<'EOF'
F1                T  event(DevSecret(pkH,did,md,m))&&attacker_p1(m)==>event(LeakHost(pkH))
F2                T  event(HostSecret(pkH,did,mode_dev,th3,m))&&attacker_p1(m)==>event(LeakDev(did))
F3                T  event(HostSecret(pkH,did,mode_pair,th3,m))&&attacker_p1(m)==>event(HostTicket(th3,t))&&event(LeakT(t))
F4                T  not(event(HostPairedSecret(pkH,th3,dk))&&attacker_p1(dk))
F5a               T  event(DevAccept(pkH,did,md,th3,kd,kh,ch,rs))&&attacker_p1(kd)==>event(LeakHost(pkH))
F5b               T  event(DevAccept(pkH,did,md,th3,kd,kh,ch,rs))&&attacker_p1(kh)==>event(LeakHost(pkH))
F5c               T  event(DevAccept(pkH,did,md,th3,kd,kh,ch,rs))&&attacker_p1(rs)==>event(LeakHost(pkH))
EOF
;;
    resume) cat <<'EOF'
reach:device      F  notevent(DevResumed(pkH,did,ch,rs,t2,nd))
reach:host        F  notevent(HostSwitch(pkH,did,ch,rs,t2,nd))
R1                T  inj-event(HostSwitch(pkH,did,ch,rs,t2,nd))==>inj-event(DevSentR3(pkH,did,ch,rs,t2,nd))||event(LeakDev(did))
R2                T  inj-event(DevResumed(pkH,did,ch,rs,t2,nd))==>inj-event(HostSwitch(pkH,did,ch,rs,t2,nd))||event(LeakHost(pkH))
R3                T  event(DevGotR2(pkH,did,ch,rs,t2))==>event(HostSentR2(pkH,did,ch,rs,t2))||event(LeakHost(pkH))
R4                T  event(HostSwitch(pkH,did,ch,rs,t2,nd))==>event(DevSentM3(pkH,did,mode_dev,th3,kd,kh,ch,rs))||event(LeakDev(did))
R4b               T  event(HostSwitch(pkH,did,ch,rs,t2,nd))==>event(HostAccept(pkH,did,mode_dev,th3,kd,kh,ch,rs))
R5a               T  event(HostAccept(pkH,did,mode_dev,th3,kd,kh,ch,rs))&&attacker_p1(rs)==>event(LeakDev(did))
R5b               T  event(DevAccept(pkH,did,mode_dev,th3,kd,kh,ch,rs))&&attacker_p1(rs)==>event(LeakHost(pkH))
EOF
;;
    sealed) cat <<'EOF'
reach:command     F  notevent(HostAcceptSealed(pkH,did,e,cmd))
reach:push        F  notevent(DevAcceptPush(pkH,did,m))
reach:offer       F  notevent(HostAcceptOffer(pkH,t,pkD,bpk,at,rp))
S1                T  event(HostAcceptSealed(pkH,did,e,cmd))==>event(DevSealed(pkH,did,e,cmd))||event(LeakDev(did))
S2                F  inj-event(HostAcceptSealed(pkH,did,e,cmd))==>inj-event(DevSealed(pkH,did,e,cmd))||event(LeakDev(did))
S3                T  event(DevSealed(pkH,did,e,cmd))&&attacker(cmd)==>event(LeakHostBox(pkH))
S4                T  event(DevAcceptPush(pkH,did,m))==>event(HostPushed(pkH,did,m))||event(LeakHost(pkH))
S5                T  event(HostPushed(pkH,did,m))&&attacker(m)==>event(LeakDevBox(did))
S6                T  event(HostAcceptOffer(pkH,t,pkD,bpk,at,rp))==>event(DevSentOffer(pkH,t,pkD,bpk,at,rp))||event(LeakT(t))
S7                T  event(HostAcceptOffer(pkH,t,pkD,bpk,at,rp))&&event(DevKey(pkD))==>event(DevSentOffer(pkH,t,pkD,bpk,at,rp))||event(LeakDev(id(pkD)))
EOF
;;
    revocation) cat <<'EOF'
reach:handshake   F  notevent(HostAccept1(pkH,did,e))
reach:resume      F  notevent(HostSwitch1(pkH,did,ch,e))
reach:command     F  notevent(HostAcceptSealed1(pkH,did,e,cmd))
reach:b-handshake F  notevent(HostAccept1(pkH,did,eB2[]))
reach:b-resume    F  notevent(HostSwitch1(pkH,did,ch,eB2[]))
reach:b-command   F  notevent(HostAcceptSealed1(pkH,did,eB2[],cmd))
reach:straddle-handshake F  notevent(HostStraddled(k_handshake,did,e))
reach:straddle-resume F  notevent(HostStraddled(k_resume,did,e))
reach:straddle-command F  notevent(HostStraddled(k_command,did,e))
V1                T  not(event(HostAccept1(pkH,did,e))&&event(Revoked(pkH,did,e)))
V2                T  not(event(HostSwitch1(pkH,did,ch,e))&&event(Revoked(pkH,did,e)))
V3                T  not(event(HostAcceptSealed1(pkH,did,e,cmd))&&event(Revoked(pkH,did,e)))
V4                T  event(HostAcceptSealed1(pkH,id(pkD),e,cmd))&&event(DevKey(pkD))==>event(DevSealed1(pkH,id(pkD),e,cmd))||event(DevSealed(pkH,id(pkD),e,cmd))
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
keep-pairing-channel   resume     R4b a pairing channel of a device in the host's list is kept as resumable
sig-no-host            sealed     S1  the signature in a sealed message doesn't cover the host id
offer-unsigned         sealed     S7  the signature in a pair.offer isn't checked
offer-no-reply         sealed     S6  the ticket proof of a pair.offer leaves out the reply address
hs-stale-list          revocation V1  after a revocation the host still checks its old device list
resume-any-enrollment  revocation V2  a resumption checks the device, not the channel's enrollment
sealed-any-enrollment  revocation V3  a sealed command's enrollment isn't checked
register-no-recheck    revocation V1  a handshake in flight at the revocation isn't checked again before its channel is kept
switch-no-recheck      revocation V2  a resumption in flight at the revocation isn't checked again before the channel moves
act-no-recheck         revocation V3  a sealed command opened before the revocation isn't checked again before it acts
"

variant() { # name -> "model query", or nothing
  echo "$VARIANTS" | awk -v n="$1" '$1 == n { print $2, $3 }'
}

# Writes a copy of the model and library (from the snapshot taken when the run started,
# so that every job reads the same files) to $2, with the lines of variant $1 switched.
build() {
  local v=$1 dir=$2 f
  for f in denrei.pvl "$3.pv"; do
    perl -ne '
      BEGIN { $v = shift @ARGV }
      next if /\(\*-\Q$v\E\*\)/;
      s/^(\s*)\(\*\+\Q$v\E: (.*?) \*\)\s*$/$1$2\n/;
      print;
    ' "$v" "$SRC/$f" > "$dir/$f" || exit 1
  done
}

fail() { # name, message...
  local name=$1; shift
  echo "FAIL $name: $*" > "$RESULTS/$name"
  exit 1
}

run_one() { # name -> writes $RESULTS/name.log (copied to $OUT) and $RESULTS/name
  local name=$1 model q dir v log=$RESULTS/$1.log
  v=$(variant "$name")
  if [ -n "$v" ]; then
    model=${v% *} q=${v#* }
    dir=$(mktemp -d) || fail "$name" "no temporary directory"
    build "$name" "$dir" "$model" || { rm -rf "$dir"; fail "$name" "the variant could not be built"; }
  else
    model=$name q= dir=$SRC
  fi
  # The results are compared with the numbers ProVerif gives the variables of a query taken
  # out, so no name in the files this run reads may end in _<number>: it would read as a
  # variable of another name. Checked here, after a variant is built.
  if grep -nE '[A-Za-z][A-Za-z0-9_]*_[0-9]+([^A-Za-z0-9_]|$)' "$dir/denrei.pvl" "$dir/$model.pv" > /dev/null; then
    [ "$dir" = "$SRC" ] || rm -rf "$dir"
    fail "$name" "a name in the model ends in _<number> (see check.sh)"
  fi
  # Into this run's own directory, so that a second run with the same OUT can't be read
  # here, and then copied to OUT to be looked at.
  "$PROVERIF" -lib "$dir/denrei.pvl" "$dir/$model.pv" > "$log" 2>&1
  local status=$?
  [ "$dir" = "$SRC" ] || rm -rf "$dir"
  rm -f "$OUT/$name.log" 2> /dev/null   # whether it goes is told by the copy
  cp "$log" "$OUT/$name.log" || fail "$name" "the log could not be written to $OUT"
  if [ $status != 0 ]; then
    { echo "FAIL $name: ProVerif failed (exit $status)"; tail -3 "$log"; } > "$RESULTS/$name"
    exit 1
  fi
  # Results in query order, without the weaker results ProVerif adds in parentheses.
  grep '^RESULT ' "$log" | grep -v '^RESULT (' |
    awk -v name="$name" -v only="$q" -v want=<(queries "$model") '
      function verdict(l) {
        if (l ~ / is true\.$/) return "T"
        if (l ~ / is false\.$/) return "F"
        return "?"
      }
      # ProVerif numbers the variables of a query (pkH_8); the expected formulas leave those
      # numbers out. Only a number at the end of a name is taken off, and two names that
      # would then read alike are refused, so a formula that says something else cannot
      # compare equal. No name in the model itself ends in _<number> (refused above).
      function norm(x,   out, tok, base) {
        delete seen
        clash = ""
        out = ""
        while (length(x) > 0) {
          if (match(x, /^[A-Za-z][A-Za-z0-9_]*/)) {
            tok = substr(x, 1, RLENGTH)
            x = substr(x, RLENGTH + 1)
            base = tok
            sub(/_[0-9]+$/, "", base)
            if (base in seen && seen[base] != tok) clash = base " (" seen[base] ", " tok ")"
            seen[base] = tok
            out = out base
          } else {
            out = out substr(x, 1, 1)
            x = substr(x, 2)
          }
        }
        return out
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
        f = $0
        sub(/^RESULT /, "", f)
        sub(/ is true\.$/, "", f); sub(/ is false\.$/, "", f); sub(/ cannot be proved\.$/, "", f)
        gsub(/ /, "", f)
        f = norm(f)
        if (clash != "") {
          say(sprintf("FAIL %-12s %-18s two names read alike once the numbers are off: %s",
              name, qname[i], clash))
          say("     rename one of them in the query")
          next
        }
        if (f != qmark[i]) {
          say(sprintf("FAIL %-12s %-18s is not the query expected here:", name, qname[i]))
          say("     expected " qmark[i])
          say("     got      " f)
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
    ' > "$RESULTS/$name"
  exit $?
}

if [ "${1:-}" = --one ]; then # internal: one job, for xargs
  OUT=$2 RESULTS=$3 run_one "$4"
  exit $?
fi

command -v "$PROVERIF" > /dev/null || { echo "ProVerif not found; set PROVERIF" >&2; exit 2; }

models="handshake fs resume sealed revocation"
variants=$(echo "$VARIANTS" | awk 'NF { print $1 }') || exit 2
# As many as the table lists: a list that was cut short must not pass for the whole suite.
listed=$(echo "$VARIANTS" | grep -c '^[a-z]')
[ "$listed" -gt 0 ] 2> /dev/null &&
  [ "$(printf '%s\n' $variants | grep -c .)" = "$listed" ] ||
  { echo "the variants could not be read" >&2; exit 2; }
# Each name belongs to one job: a variant that repeats another name, or a model's, would
# take its place and leave that one unrun.
for n in $variants; do
  case " $models " in *" $n "*) echo "variant $n is also a model" >&2; exit 2 ;; esac
  [ "$(printf '%s\n' $variants | grep -cx "$n")" = 1 ] ||
    { echo "variant $n is listed twice" >&2; exit 2; }
done
case ${1:-} in
  "") names="$models $variants" ;;
  --models) names=$models ;;
  --variants) names=$variants ;;
  *) names="$*" ;;
esac
# An empty or blank selection would run nothing and pass.
[ "$(printf '%s\n' $names | grep -c .)" -gt 0 ] || { echo "nothing to run" >&2; exit 2; }
for n in $names; do
  if [ -z "$(queries "$n")" ] && [ -z "$(variant "$n")" ]; then
    echo "unknown model or variant: $n" >&2; exit 2
  fi
done

if [ -z "${OUT:-}" ]; then
  OUT=$(mktemp -d) || exit 2
  trap 'rm -rf "$OUT"' EXIT
fi
JOBS_OK=$(printf '%s' "$JOBS" | grep -c '^[1-9][0-9]*$')
[ "$JOBS_OK" = 1 ] || { echo "JOBS must be a positive number" >&2; exit 2; }
mkdir -p "$OUT" || { echo "cannot write to $OUT" >&2; exit 2; }
# The results of this run alone: a fresh directory, so nothing an earlier run left can be
# taken for a result of this one.
RESULTS=$(mktemp -d) || exit 2
# One snapshot of the models for the whole run, so that an edit while it runs can't leave
# the results covering a mixture of versions.
SRC=$(mktemp -d) || exit 2
trap 'rm -rf "$RESULTS" "$SRC"' EXIT
cp denrei.pvl ./*.pv "./$(basename "$0")" "$SRC" || { echo "cannot copy the models to $SRC" >&2; exit 2; }
export PROVERIF SRC
status=0
# Each job runs the snapshot's copy of this script, so its tables and the models it reads
# are the ones this run started with, whatever happens to the working directory meanwhile.
printf '%s\n' $names |
  xargs -P "$JOBS" -n 1 bash "$SRC/$(basename "$0")" --one "$OUT" "$RESULTS" || status=1

for n in $names; do
  if [ ! -s "$RESULTS/$n" ]; then
    echo "FAIL $n: no result (the run did not finish)"
    status=1
    continue
  fi
  cat "$RESULTS/$n" || status=1
  if grep -q '^FAIL' "$RESULTS/$n"; then status=1; fi
done
if [ $status = 0 ]; then echo "all as expected"; else echo "unexpected results" >&2; fi
exit $status
