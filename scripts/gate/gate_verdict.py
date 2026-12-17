"""Judge regression gate results against floors and the newest baseline.

  python3 -I gate_verdict.py --results <run dir> [--rerun <run dir>]
      [--checks scripts/gate/checks] [--baselines reports/reference/gate_baselines]
      [--only G1,G4] [--out summary.md] [--list-failing] [--write-baseline <version>]

A run dir holds one `<ID>.json` per journey (scripts/gate/README.md, SEAM 1)
and `journeys.json` ({"G1": {"exit": 0, "reason": ""}}) from run_gate.ps1.
`checks/<ID>.json` maps a metric key (or an fnmatch pattern such as
`*.lr_corr`; an exact key wins) to {"floor", "better", "tol_pct", "tol_abs"}.

A metric FAILS when it is worse than its floor, or worse than the newest
baseline holding it by more than the allowed drop (the larger of tol_pct and
tol_abs). With --rerun, a metric fails only if it failed in both runs; a
journey that could not measure fails. Exit 0 = PASS, 1 = FAIL, 2 = bad input.
--list-failing prints the IDs to rerun (one per line) and exits 0.
Stdlib only.
"""
import argparse
import fnmatch
import json
import os
import re
import sys


def load(path):
    with open(path, encoding='utf-8') as f:
        return json.load(f)


def version_key(name):
    nums = re.findall(r'\d+', name.split('-')[0])
    return tuple(int(n) for n in nums)


def baselines(dirpath):
    """[(version, {ID: {metric: number}})], newest first."""
    out = []
    if dirpath and os.path.isdir(dirpath):
        for fn in os.listdir(dirpath):
            if fn.endswith('.json'):
                version = fn[:-5]
                try:
                    out.append((version, load(os.path.join(dirpath, fn))))
                except (OSError, ValueError):
                    continue
    out.sort(key=lambda vb: version_key(vb[0]), reverse=True)
    return out


def check_for(checks, metric):
    if metric in checks:
        return checks[metric]
    for pattern, rule in checks.items():
        if any(ch in pattern for ch in '*?[') and fnmatch.fnmatchcase(metric, pattern):
            return rule
    return None


def judge(value, rule, base):
    """(ok, why) for one number."""
    better = rule.get('better', 'higher')
    if better not in ('higher', 'lower'):
        raise ValueError(f'better must be higher or lower, not {better!r}')
    higher = better == 'higher'
    if value is None:
        return False, 'missing'
    floor = rule.get('floor')
    if floor is not None and (value < floor if higher else value > floor):
        return False, f'past floor {floor}'
    if base is not None and ('tol_pct' in rule or 'tol_abs' in rule):
        drop = max(abs(base) * rule.get('tol_pct', 0) / 100.0, rule.get('tol_abs', 0))
        limit = base - drop if higher else base + drop
        if value < limit if higher else value > limit:
            return False, f'worse than baseline {base} by more than {round(drop, 4)}'
    return True, ''


def run_state(rundir, jid):
    """(metrics or None, header dict, reason)."""
    if not rundir:
        return None, {}, 'not rerun'
    state = {}
    jpath = os.path.join(rundir, 'journeys.json')
    if os.path.exists(jpath):
        state = load(jpath).get(jid, {})
    rpath = os.path.join(rundir, f'{jid}.json')
    if not os.path.exists(rpath):
        return None, {}, state.get('reason') or f'no {jid}.json'
    try:
        res = load(rpath)
    except (OSError, ValueError) as e:
        return None, {}, f'unreadable {jid}.json: {e}'
    if state.get('exit', 0) != 0:
        return None, res, state.get('reason') or f'journey exit {state.get("exit")}'
    metrics = {k: v for k, v in (res.get('metrics') or {}).items()
               if isinstance(v, (int, float)) and not isinstance(v, bool)}
    if not metrics:
        return None, res, 'no numbers'
    return metrics, res, ''


def fmt(v):
    if v is None:
        return '-'
    if isinstance(v, float):
        return f'{v:.4g}'
    return str(v)


def main():
    p = argparse.ArgumentParser()
    here = os.path.dirname(os.path.abspath(__file__))
    root = os.path.abspath(os.path.join(here, '..', '..'))
    p.add_argument('--results', required=True)
    p.add_argument('--rerun')
    p.add_argument('--checks', default=os.path.join(here, 'checks'))
    p.add_argument('--baselines', default=os.path.join(root, 'reports', 'reference', 'gate_baselines'))
    p.add_argument('--only', default='')
    p.add_argument('--out')
    p.add_argument('--list-failing', action='store_true')
    p.add_argument('--write-baseline')
    a = p.parse_args()

    if not os.path.isdir(a.results):
        print(f'no results dir {a.results}', file=sys.stderr)
        return 2
    ids = [s.strip().upper() for s in a.only.split(',') if s.strip()]
    if not ids:
        found = set()
        for d in (a.results, a.rerun):
            if d and os.path.isdir(d):
                found |= {fn[:-5] for fn in os.listdir(d) if re.fullmatch(r'G\d+\.json', fn)}
                jpath = os.path.join(d, 'journeys.json')
                if os.path.exists(jpath):
                    found |= set(load(jpath))
        ids = sorted(found, key=lambda s: int(s[1:]) if s[1:].isdigit() else 0)
    if not ids:
        print('no journeys in the results', file=sys.stderr)
        return 2

    bases = baselines(a.baselines)
    rj = os.path.join(a.rerun, 'journeys.json') if a.rerun else ''
    rerun_ids = set(load(rj)) if rj and os.path.exists(rj) else set()
    lines, failing, final_numbers = [], [], {}
    overall = True
    for jid in ids:
        cpath = os.path.join(a.checks, f'{jid}.json')
        checks = load(cpath) if os.path.exists(cpath) else {}
        m1, head1, why1 = run_state(a.results, jid)
        m2, head2, why2 = run_state(a.rerun, jid) if jid in rerun_ids else (None, {}, None)
        rerun = why2 is not None
        head = {**head1, **{k: v for k, v in head2.items() if k != 'notes'}}
        base_ver, base = None, {}
        for ver, b in bases:
            if jid in b:
                base_ver, base = ver, b[jid]
                break
        lines.append(f'## {jid}: {head.get("title", "")}')
        lines.append(f'commit `{head.get("commit", "?")}` build {head.get("build", "?")}, '
                     f'started {head.get("started_utc", "?")}, peers {head.get("peers", {})}, '
                     f'baseline {base_ver or "none"}')
        verdict = True
        rows = []
        if m1 is None and (not rerun or m2 is None):
            verdict = False
            lines.append(f'**COULD NOT MEASURE**: {why1}' + (f'; rerun: {why2}' if rerun else ''))
            failing.append(jid)
        else:
            keys = sorted(set(m1 or {}) | set(m2 or {}) | {k for k in checks if not any(c in k for c in '*?[')})
            numbers = {}
            any_fail_first = False
            for k in keys:
                rule = check_for(checks, k)
                v1 = (m1 or {}).get(k)
                v2 = (m2 or {}).get(k) if rerun else None
                b = base.get(k) if isinstance(base.get(k), (int, float)) else None
                if rule is None:
                    rows.append((k, v1, v2, None, b, 'info'))
                    numbers[k] = v2 if rerun and v2 is not None else v1
                    continue
                ok1, w1 = judge(v1, rule, b) if m1 is not None else (False, why1)
                any_fail_first |= not ok1
                if rerun and m2 is not None:
                    ok2, w2 = judge(v2, rule, b)
                    ok = ok1 or ok2
                    why = '' if ok else f'{w1}; rerun {w2}'
                elif rerun:
                    ok, why = ok1, w1 if ok1 else f'{w1}; rerun could not measure: {why2}'
                else:
                    ok, why = ok1, w1
                verdict &= ok
                numbers[k] = v2 if rerun and v2 is not None else v1
                rows.append((k, v1, v2, rule, b, 'ok' if ok else f'FAIL ({why})'))
            if any_fail_first and not rerun:
                failing.append(jid)
            if not verdict and rerun:
                failing.append(jid)
            final_numbers[jid] = {k: v for k, v in numbers.items() if v is not None}
            lines.append('')
            lines.append('| metric | value | rerun | floor | better | baseline | allowed drop | verdict |')
            lines.append('|---|---|---|---|---|---|---|---|')
            for k, v1, v2, rule, b, res in rows:
                rule = rule or {}
                tol = ', '.join(f'{x} {rule[x]}' for x in ('tol_pct', 'tol_abs') if x in rule)
                lines.append(f'| {k} | {fmt(v1)} | {fmt(v2) if rerun else ""} | {fmt(rule.get("floor"))} | '
                             f'{rule.get("better", "")} | {fmt(b)} | {tol} | {res} |')
        for n in (head1.get('notes') or []):
            lines.append(f'- {n}')
        for n in (head2.get('notes') or []):
            lines.append(f'- rerun: {n}')
        lines.append(f'**{jid}: {"PASS" if verdict else "FAIL"}**')
        lines.append('')
        overall &= verdict

    if a.list_failing:
        for jid in failing:
            print(jid)
        return 0

    top = [f'# Regression gate: {"PASS" if overall else "FAIL"}', '',
           f'results `{a.results}`' + (f', rerun `{a.rerun}`' if a.rerun else ''), '']
    text = '\n'.join(top + lines) + '\n'
    if a.out:
        with open(a.out, 'w', encoding='utf-8') as f:
            f.write(text)
    print(text)

    if a.write_baseline:
        if not overall:
            print('not writing a baseline: the gate failed', file=sys.stderr)
        else:
            os.makedirs(a.baselines, exist_ok=True)
            path = os.path.join(a.baselines, f'{a.write_baseline}.json')
            stored = load(path) if os.path.exists(path) else {}
            stored.update(final_numbers)
            with open(path, 'w', encoding='utf-8') as f:
                json.dump(stored, f, indent=1, sort_keys=True)
                f.write('\n')
            print(f'baseline written: {path}')
    return 0 if overall else 1


if __name__ == '__main__':
    try:
        sys.exit(main())
    except (ValueError, KeyError) as e:
        print(f'bad input: {e}', file=sys.stderr)
        sys.exit(2)
