#!/bin/bash
# release-gate.sh — the rhYdesk release gate (task dp6 step 5, issue #5).
#
# A release happens only when rhYdesk performs on par with TailRemote AND is
# far easier to use. This script checks every point of that, prints each as
# PASS or MISSING, and exits 1 when any is missing. Nothing is created here:
# rhY's approval file (docs/release-approval) is added by rhY alone.
#
# Points checked:
#   1. tr4 head-to-head results for the commit being released, or for code
#      unchanged since the commit tr4 measured (f66ee05).
#   2. From those results: p95 input delay not worse than TailRemote, unique
#      frames per second not lower, no extra freezes.
#   3. The measured network table of dp2 in docs/design/direct-p2p.md.
#   4. The reinstall gate of rk12: docs/REINSTALL.md and a log in
#      build/reinstall-gate/ saying "REINSTALL GATE: PASS".
#   5. docs/EASE.md step count within the dp6 targets (at most 5 decisions on
#      one network, no account, no terminal, no router page, one code, later
#      connections one click).
#   6. rhY's approval in docs/release-approval (only rhY adds it).
#
# Usage:
#   bash scripts/release-gate.sh            check this checkout
#   bash scripts/release-gate.sh --selftest prove with sample data that each
#                                           missing or failed point blocks
set -u

REPO=$(cd "$(dirname "$0")/.." && pwd)
ROOT="${RHYDESK_GATE_ROOT:-$REPO}"
CSV="$ROOT/docs/performance-results.csv"
DESIGN="$ROOT/docs/design/direct-p2p.md"
REINSTALL_DOC="$ROOT/docs/REINSTALL.md"
REINSTALL_LOG="$ROOT/build/reinstall-gate"
EASE="$ROOT/docs/EASE.md"
APPROVAL="$ROOT/docs/release-approval"
# The commit tr4 measured rhYdesk at (docs/PERFORMANCE.md, task tr4).
TR4_BASE="${RHYDESK_TR4_BASE:-f66ee05}"
# Code paths the head-to-head result depends on.
MEASURED_PATHS=(
    scripts/head2head
    crates/rhydesk-cli/tests/perf_input_to_display.rs
    crates/rhydesk-daemon/src/desktop.rs
    crates/rhydesk-daemon/src/session.rs
    crates/rhydesk-session/src
    crates/rhydesk-quic/src
)

MISSING=0
pass() { printf 'PASS  %s\n' "$1"; }
missing() { printf 'MISSING  %s\n' "$1"; MISSING=$((MISSING + 1)); }

# Median of a column, one value per line piped in.
median() { sort -n | awk '{a[NR]=$1} END {if (NR) print a[int((NR + 1) / 2)]}'; }

csv_column() { # product, column
    awk -F, -v p="$1" -v c="$2" \
        '$3==p && $7=="loopback" && $1!="run_id" {print $c}' "$CSV"
}

check_tr4_results() {
    if [ ! -f "$CSV" ]; then
        missing "tr4 head-to-head results: $CSV absent"
        return
    fi
    local rh tr
    rh=$(awk -F, '$3=="rhYdesk" && $7=="loopback" && $1!="run_id"' "$CSV" | wc -l)
    tr=$(awk -F, '$3=="TailRemote" && $7=="loopback" && $1!="run_id"' "$CSV" | wc -l)
    if [ "$rh" -lt 5 ] || [ "$tr" -lt 5 ]; then
        missing "tr4 head-to-head results: need at least five paired runs ($rh rhYdesk, $tr TailRemote)"
        return
    fi
    local changed
    changed=$(git -C "$REPO" diff --name-only "${TR4_BASE}..HEAD" -- "${MEASURED_PATHS[@]}" 2>/dev/null)
    if [ -n "$changed" ]; then
        missing "tr4 head-to-head results: measured code changed since $TR4_BASE: $(echo "$changed" | tr '\n' ' ')"
        return
    fi
    pass "tr4 head-to-head results for the released code ($TR4_BASE, $rh paired runs)"
}

check_tr4_numbers() {
    if [ ! -f "$CSV" ]; then
        missing "tr4 numbers: $CSV absent"
        return
    fi
    local rh_p95 tr_p95 rh_fps tr_fps rh_frz tr_frz
    rh_p95=$(csv_column rhYdesk 19 | median)
    tr_p95=$(csv_column TailRemote 19 | median)
    rh_fps=$(csv_column rhYdesk 21 | median)
    tr_fps=$(csv_column TailRemote 21 | median)
    rh_frz=$(csv_column rhYdesk 25 | median)
    tr_frz=$(csv_column TailRemote 25 | median)
    if [ -z "$rh_p95" ] || [ -z "$tr_p95" ]; then
        missing "tr4 numbers: no loopback rows to compare"
        return
    fi
    local failed=0
    awk -v a="$rh_p95" -v b="$tr_p95" 'BEGIN {exit !(a > b)}' && {
        missing "p95 input delay worse than TailRemote (rhYdesk ${rh_p95} ms vs TailRemote ${tr_p95} ms)"
        failed=1
    }
    awk -v a="$rh_fps" -v b="$tr_fps" 'BEGIN {exit !(a < b)}' && {
        missing "unique frames per second lower than TailRemote (rhYdesk ${rh_fps} vs TailRemote ${tr_fps})"
        failed=1
    }
    awk -v a="$rh_frz" -v b="$tr_frz" 'BEGIN {exit !(a > b)}' && {
        missing "extra freezes over TailRemote (rhYdesk ${rh_frz} vs TailRemote ${tr_frz})"
        failed=1
    }
    [ "$failed" = 0 ] && pass "tr4 numbers: p95 ${rh_p95} ms <= TailRemote, fps ${rh_fps} >= TailRemote, freezes ${rh_frz} <= TailRemote"
}

check_dp2_table() {
    if [ ! -f "$DESIGN" ]; then
        missing "dp2 measured network table: $DESIGN absent"
        return
    fi
    if grep -qi 'measured' "$DESIGN" && grep -qE '^\|.*[0-9]+ ?ms.*\|' "$DESIGN"; then
        pass "dp2 measured network table in docs/design/direct-p2p.md"
    else
        missing "dp2 measured network table: docs/design/direct-p2p.md has no measured per-router table"
    fi
}

check_rk12() {
    local failed=0
    if [ ! -s "$REINSTALL_DOC" ]; then
        missing "rk12 reinstall gate: docs/REINSTALL.md absent or empty"
        failed=1
    fi
    if ! grep -rlq "REINSTALL GATE: PASS" "$REINSTALL_LOG" 2>/dev/null; then
        missing "rk12 reinstall gate: no log in build/reinstall-gate/ saying REINSTALL GATE: PASS"
        failed=1
    fi
    [ "$failed" = 0 ] && pass "rk12 reinstall gate: docs/REINSTALL.md and a PASS log in build/reinstall-gate/"
}

check_ease() {
    if [ ! -s "$EASE" ]; then
        missing "docs/EASE.md absent or empty"
        return
    fi
    local dec
    dec=$(sed -n 's/^EASE-DECISIONS-RHYDESK-SAME-NETWORK: \([0-9]\+\)$/\1/p' "$EASE")
    if [ -z "$dec" ]; then
        missing "docs/EASE.md: no EASE-DECISIONS-RHYDESK-SAME-NETWORK line"
        return
    fi
    if [ "$dec" -gt 5 ]; then
        missing "docs/EASE.md step count: $dec decisions on one network, target is at most 5"
        return
    fi
    if ! grep -q '^EASE-TARGETS:.*account=none.*terminal=none.*router-page=none.*one-code=yes.*later-connections=one-click' "$EASE"; then
        missing "docs/EASE.md: targets line missing (no account, no terminal, no router page, one code, one-click later connections)"
        return
    fi
    pass "docs/EASE.md: $dec decisions on one network, targets met"
}

check_approval() {
    if [ ! -e "$APPROVAL" ]; then
        missing "rhY's approval: docs/release-approval absent (only rhY adds it)"
    else
        pass "rhY's approval present in docs/release-approval"
    fi
}

run_checks() {
    check_tr4_results
    check_tr4_numbers
    check_dp2_table
    check_rk12
    check_ease
    check_approval
    if [ "$MISSING" -gt 0 ]; then
        printf '%d point(s) missing; no release.\n' "$MISSING"
        return 1
    fi
    printf 'All points pass; a release may go ahead once rhY has added docs/release-approval.\n'
    return 0
}

selftest() {
    local sandbox="$REPO/build/release-gate-selftest"
    rm -rf "$sandbox"
    mkdir -p "$sandbox/docs/design" "$sandbox/build/reinstall-gate"
    # Every artifact the checks read lives in the sandbox, never in the repo.
    CSV="$sandbox/docs/performance-results.csv"
    DESIGN="$sandbox/docs/design/direct-p2p.md"
    REINSTALL_DOC="$sandbox/docs/REINSTALL.md"
    REINSTALL_LOG="$sandbox/build/reinstall-gate"
    EASE="$sandbox/docs/EASE.md"
    APPROVAL="$sandbox/docs/release-approval"
    local rc out fails=0

    make_csv() { # rhYdesk p95, rhYdesk fps, rhYdesk freezes
        {
            echo 'run_id,pair_id,product,build_sha256,host,viewer,scenario,workload,route,width,height,refresh_hz,rtt_ms,loss_pct,jitter_ms,duration_s,input_samples,input_p50_ms,input_p95_ms,input_p99_ms,unique_display_fps,dropped_frames,gap_p95_ms,gap_p99_ms,freezes_over_250ms,suite_freezes,text_ssim,motion_quality_metric,motion_quality_value,wire_bytes,host_cpu_pct,viewer_cpu_pct,host_gpu_pct,viewer_gpu_pct,host_ram_mib,viewer_ram_mib,host_watts,viewer_watts,queue_age_p95_ms,recovery_ms,notes'
            local i
            for i in 1 2 3 4 5; do
                echo "st-loopback,,rhYdesk,,linux-xvfb,linux-xvfb,loopback,typing-then-motion,loopback,1024,768,,,0,0,3.0,24,24,$1,83,59.8,0,17,17,0,,,,,165312,,,,,,,,,,,0,0,sample"
                echo "st-loopback,,TailRemote,,linux-headless-sway,chrome-cdp,loopback,typing-then-motion,loopback,1024,768,,,0,0,3.0,24,3000.0,3000.0,3000.0,2.0,0,,,1,,,,9911,,,,,,,,,,,,,,0,0,sample"
            done
        } > "$CSV"
    }

    good_sandbox() {
        make_csv 56
        printf '# design\n\n## Measured\n\n| kind | time | probes | input p95 |\n| --- | --- | --- | --- |\n| cone | 0.2 s | 181 | 24 ms |\n' > "$DESIGN"
        echo '# Reinstall' > "$REINSTALL_DOC"
        echo 'REINSTALL GATE: PASS' > "$REINSTALL_LOG/gate.log"
        cp "$REPO/docs/EASE.md" "$EASE"
        echo 'approved by rhY' > "$APPROVAL"
    }

    expect() { # label, expected exit, expected MISSING substring, base
        local label="$1" want_rc="$2" want="$3" base="${4:-$TR4_BASE}"
        out=$(RHYDESK_GATE_ROOT="$sandbox" RHYDESK_TR4_BASE="$base" bash "$REPO/scripts/release-gate.sh" 2>&1)
        rc=$?
        if [ "$rc" != "$want_rc" ] || { [ -n "$want" ] && ! grep -q "$want" <<< "$out"; }; then
            printf 'FAIL  %s (exit %s, wanted %s, missing "%s")\n' "$label" "$rc" "$want_rc" "$want"
            fails=$((fails + 1))
        else
            printf 'PASS  %s\n' "$label"
        fi
    }

    # 1. Every point present: the gate passes. The base is HEAD so the
    # measured-code check sees no change.
    good_sandbox
    expect "all points present passes" 0 "" HEAD
    # 2. No results at all.
    good_sandbox; rm -f "$CSV"
    expect "absent results block" 1 "tr4 head-to-head results"
    # 3. Measured code changed since tr4 (main before tr4 changes session.rs).
    good_sandbox
    expect "changed measured code blocks" 1 "measured code changed" 3377615
    # 4. Numbers worse than TailRemote.
    good_sandbox; make_csv 3500
    expect "worse p95 blocks" 1 "p95 input delay worse"
    # 5. No measured network table.
    good_sandbox; echo '# design, no table' > "$DESIGN"
    expect "absent dp2 table blocks" 1 "dp2 measured network table"
    # 6. No reinstall gate log.
    good_sandbox; rm -f "$REINSTALL_LOG/gate.log"
    expect "absent reinstall gate blocks" 1 "rk12 reinstall gate"
    # 7. Too many decisions.
    good_sandbox
    sed -i 's/^EASE-DECISIONS-RHYDESK-SAME-NETWORK: 5$/EASE-DECISIONS-RHYDESK-SAME-NETWORK: 7/' "$EASE"
    expect "too many decisions blocks" 1 "step count"
    # 8. No approval.
    good_sandbox; rm -f "$APPROVAL"
    expect "absent approval blocks" 1 "rhY's approval"

    rm -rf "$sandbox"
    if [ "$fails" -gt 0 ]; then
        printf 'selftest: %d scenario(s) failed\n' "$fails"
        return 1
    fi
    printf 'selftest: every missing or failed point blocks\n'
    return 0
}

if [ "${1:-}" = "--selftest" ]; then
    selftest
    exit $?
fi

run_checks
exit $?