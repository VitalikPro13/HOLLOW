"""Screen share numbers for the regression gate, read from hollow_debug.log.

Reads only lines the app already writes: the viewer's 5 s
`[HOLLOW-SCREEN] Recv stats:` windows (share_recv_stats.dart), the sharer's
10 s `[HOLLOW-SCREEN] Send stats:` readings (screen_share_service.dart) and the
Rust `Send signal screen_watch` line that marks a watch request. Stdlib only.

  parse_share.py share --sender a.log --viewer b.log [--skip-s 10]
      G1/G3: one share leg watched start to end.
  parse_share.py rejoin --late c.log --rewatch b.log
      G2: a late viewer and a returning viewer, each from its watch request
      to the first decoded frame, then what it decodes.

Prints one JSON object of numbers ("metrics") plus "notes"; exit 2 when a
log holds nothing to measure.
"""
import argparse
import json
import re
import statistics
import sys

TS = r'^\[(\d+)\] '
RECV = re.compile(TS + r'.*\[HOLLOW-SCREEN\] Recv stats: (.*)$')
SEND = re.compile(TS + r'.*\[HOLLOW-SCREEN\] Send stats: (.*)$')
WATCH = re.compile(TS + r'.*\[HOLLOW-VC\] Send signal (?:call_)?screen_watch ')
BLIND = re.compile(TS + r'.*\[HOLLOW-SCREEN\] Blind leg: ')

# A counter field: `name=12` on a leg's first line, `name=12 (340)` after
# (window delta, then the leg's total).
def _counter(body, name):
    m = re.search(name + r'=(\?|\d+)(?: \((\?|\d+)\))?', body)
    if not m:
        return None, None
    delta = None if m.group(1) == '?' else int(m.group(1))
    total = None if m.group(2) in (None, '?') else int(m.group(2))
    return delta, total


def _num(body, pattern):
    m = re.search(pattern, body)
    if not m or m.group(1) == '?':
        return None
    return float(m.group(1))


def percentile(values, pct):
    """Nearest rank, as fleet_metrics.ps1 Get-Percentile."""
    xs = sorted(v for v in values if v is not None)
    if not xs:
        return None
    rank = -(-pct * len(xs) // 100)  # ceil
    return xs[min(max(int(rank) - 1, 0), len(xs) - 1)]


def read_lines(path, pattern):
    out = []
    with open(path, encoding='utf-8', errors='replace') as f:
        for line in f:
            m = pattern.search(line)
            if m:
                out.append((int(m.group(1)), m.group(2) if m.lastindex and m.lastindex >= 2 else ''))
    return out


def recv_legs(path):
    """Viewer windows grouped per leg: a leg starts at a first line (no
    bracketed totals) or after a 20 s silence."""
    legs = []
    for t, body in read_lines(path, RECV):
        d_recv, total = _counter(body, 'received')
        d_dec, dec_total = _counter(body, 'decoded')
        first = re.search(r'received=\S+ \(', body) is None
        w = {
            't': t,
            'first': first,
            'fps': _num(body, r'fps=([\d.?]+)'),
            'received': d_recv,
            'decoded': d_dec,
            'decoded_total': d_dec if first else dec_total,
            'dropped': _counter(body, 'dropped')[0],
            'freezes': _counter(body, 'freezes')[0],
            'freeze_ms': _num(body, r'freezes=[^ ]*(?: \([^)]*\))?/(\d+)ms'),
            'kbps': _num(body, r'kbps=([\d.?]+)'),
            'relay': 1 if re.search(r'pair=\S*relay', body) else 0,
            'size': (re.match(r'(\S+)', body) or [None, '?'])[1],
        }
        if not legs or first or t - legs[-1][-1]['t'] > 20:
            legs.append([])
        legs[-1].append(w)
    return legs


def recv_metrics(leg, skip_s):
    """G1/G3 viewer numbers over a leg, ramp-up (first skip_s) and the last,
    partial window left out."""
    t0 = leg[0]['t']
    kept = [w for w in leg[1:-1] if w['t'] - t0 >= skip_s]
    if len(kept) < 3:
        return None
    secs = 0
    prev_t = None
    for w in leg:
        if w in kept:
            secs += w['t'] - prev_t
        prev_t = w['t']
    minutes = secs / 60 if secs else None
    fps = [w['fps'] for w in kept]
    received = sum(w['received'] or 0 for w in kept)
    dropped = sum(w['dropped'] or 0 for w in kept)
    freezes = sum(w['freezes'] or 0 for w in kept)
    freeze_ms = sum(w['freeze_ms'] or 0 for w in kept)
    return {
        'recv_fps_median': statistics.median([f for f in fps if f is not None]),
        'recv_fps_p10': percentile(fps, 10),
        'recv_fps_min': min(f for f in fps if f is not None),
        'freezes_per_min': round(freezes / minutes, 3) if minutes else None,
        'freeze_ms_per_min': round(freeze_ms / minutes, 1) if minutes else None,
        'dropped_pct': round(100 * dropped / received, 3) if received else None,
        'recv_kbps_median': percentile([w['kbps'] for w in kept], 50),
        'recv_seconds': secs,
        'route_relay': max(w['relay'] for w in kept),
    }


def send_chains(path):
    """Sharer readings grouped per outgoing leg by their monotonic encoded
    counter: two legs' lines can interleave."""
    chains = []
    for t, body in read_lines(path, SEND):
        parts = body.split(' | ')
        src = parts[0]
        frames = _num(src, r'frames=([\d?]+)')
        src_fps = _num(src, r'@([\d.?]+)fps')
        top = None
        for layer in parts[1:]:
            m = re.match(r'(\S+):(\?|\d+)x(\?|\d+)@([\d.?]+)fps', layer)
            enc = _num(layer, r'encoded=([\d?]+)')
            if not m:
                continue
            px = 0 if '?' in (m.group(2), m.group(3)) else int(m.group(2)) * int(m.group(3))
            fps = None if m.group(4) == '?' else float(m.group(4))
            cand = (px, enc or 0, fps, enc)
            if top is None or cand[:2] > top[:2]:
                top = cand
        if top is None:
            continue
        r = {'t': t, 'frames': frames, 'src_fps': src_fps, 'enc_fps': top[2], 'encoded': top[3]}
        best = None
        for c in chains:
            last = c[-1]
            if (r['encoded'] is not None and last['encoded'] is not None
                    and r['encoded'] >= last['encoded'] and t - last['t'] <= 25):
                if best is None or last['encoded'] > best[-1]['encoded']:
                    best = c
        if best is None:
            chains.append([r])
        else:
            best.append(r)
    return chains


def send_metrics(chain, skip_s):
    t0 = chain[0]['t']
    kept = [r for r in chain[:-1] if r['t'] - t0 >= skip_s]
    if len(kept) < 3:
        return None
    a, b = kept[0], kept[-1]
    span = b['t'] - a['t']
    out = {}
    if a['frames'] is not None and b['frames'] is not None and span > 0:
        out['capture_fps'] = round((b['frames'] - a['frames']) / span, 2)
    if a['encoded'] is not None and b['encoded'] is not None and span > 0:
        out['encode_fps'] = round((b['encoded'] - a['encoded']) / span, 2)
    out['capture_fps_p10'] = percentile([r['src_fps'] for r in kept], 10)
    out['encode_fps_p10'] = percentile([r['enc_fps'] for r in kept], 10)
    out['send_seconds'] = span
    return out


def first_frame_s(leg, watch_times):
    """Seconds from the watch request before this leg to its first decoded
    frame, estimated from the first window with frames back by the leg's own
    steady rate (log stamps are whole seconds: about +-1 s)."""
    start = leg[0]['t']
    anchor = max((t for t in watch_times if t <= start), default=None)
    if anchor is None:
        return None, None
    steady = [w['fps'] for w in leg[2:] if w['fps']] or [w['fps'] for w in leg if w['fps']]
    rate = statistics.median(steady) if steady else None
    for w in leg:
        if (w['decoded_total'] or 0) > 0:
            back = w['decoded_total'] / rate if rate else 0
            return max(0.0, round(w['t'] - back - anchor, 1)), anchor
    return None, anchor


def cmd_share(args):
    notes = []
    legs = recv_legs(args.viewer)
    if not legs:
        return None, ['viewer log has no Recv stats lines']
    leg = max(legs, key=lambda l: l[-1]['t'] - l[0]['t'])
    metrics = recv_metrics(leg, args.skip_s)
    if metrics is None:
        return None, [f'viewer leg too short ({len(leg)} windows)']
    notes.append(f'viewer: {len(legs)} leg(s), longest {leg[-1]["t"] - leg[0]["t"]} s at {leg[-1]["size"]}'
                 f'{", TURN-relayed pair" if metrics["route_relay"] else ", no TURN on the leg"}')
    chains = send_chains(args.sender)
    if chains:
        chain = max(chains, key=lambda c: c[-1]['t'] - c[0]['t'])
        sm = send_metrics(chain, args.skip_s)
        if sm:
            metrics.update(sm)
            notes.append(f'sender: {len(chains)} outgoing leg(s), longest {chain[-1]["t"] - chain[0]["t"]} s')
        else:
            notes.append('sender leg too short to measure')
    else:
        notes.append('sender log has no Send stats lines')
    return metrics, notes


def cmd_rejoin(args):
    metrics, notes = {}, []
    for role, path in (('late', args.late), ('rewatch', args.rewatch)):
        legs = recv_legs(path)
        watches = [t for t, _ in read_lines(path, WATCH)]
        blind = len(read_lines(path, BLIND))
        # The late viewer's measured leg is its first; the returning viewer's
        # is its last (the re-watch ends the journey), and it needs two.
        need = 1 if role == 'late' else 2
        if len(legs) < need:
            notes.append(f'{role}: {len(legs)} leg(s) in the log, no leg to judge')
            metrics[f'{role}_first_frame_s'] = 999
            continue
        leg = legs[0] if role == 'late' else legs[-1]
        metrics[f'{role}_legs'] = len(legs)
        ff, anchor = first_frame_s(leg, watches)
        if ff is None:
            notes.append(f'{role}: no decoded frame after its watch request'
                         if anchor else f'{role}: no watch request before its leg')
            ff = 999
        metrics[f'{role}_first_frame_s'] = ff
        after = [w for w in leg[1:-1]]
        fps = [w['fps'] for w in after if w['fps'] is not None]
        metrics[f'{role}_fps_median'] = statistics.median(fps) if fps else 0
        metrics[f'{role}_fps_p10'] = percentile(fps, 10) if fps else 0
        metrics[f'{role}_decoded'] = sum(w['decoded'] or 0 for w in after)
        metrics[f'{role}_blind_lines'] = blind
        notes.append(f'{role}: {len(legs)} leg(s); judged leg {leg[-1]["t"] - leg[0]["t"]} s, '
                     f'{len(after)} windows{", TURN-relayed pair" if any(w["relay"] for w in leg) else ""}')
    return metrics, notes


def main():
    p = argparse.ArgumentParser()
    sub = p.add_subparsers(dest='cmd', required=True)
    s = sub.add_parser('share')
    s.add_argument('--sender', required=True)
    s.add_argument('--viewer', required=True)
    s.add_argument('--skip-s', type=int, default=10)
    r = sub.add_parser('rejoin')
    r.add_argument('--late', required=True)
    r.add_argument('--rewatch', required=True)
    args = p.parse_args()
    metrics, notes = (cmd_share if args.cmd == 'share' else cmd_rejoin)(args)
    if not metrics:
        print(json.dumps({'metrics': {}, 'notes': notes}))
        return 2
    metrics = {k: round(v, 3) if isinstance(v, float) else v
               for k, v in metrics.items() if isinstance(v, (int, float))}
    print(json.dumps({'metrics': metrics, 'notes': notes}, indent=1))
    return 0


if __name__ == '__main__':
    sys.exit(main())
