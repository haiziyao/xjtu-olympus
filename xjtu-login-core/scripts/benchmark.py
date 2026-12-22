"""Run Core's test-only benchmark harness and emit JSON Lines on stdout."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import sys


SUITES = {
    'loopback': ('routing_benchmark', 6),
    'timeout': ('timeout_sweep', 56),
    'hedge': ('slow_proxy_benchmark', 1),
    'prewarm': ('anonymous_prewarm', 8),
    'anonymous': ('anonymous_entries', 16),
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('suite', choices=SUITES, nargs='?', default='loopback')
    parser.add_argument('--samples', type=int, help='loopback only, 1–10000 (default 3000)')
    args = parser.parse_args()
    if args.samples is not None and (args.suite != 'loopback' or not 1 <= args.samples <= 10000):
        parser.error('--samples requires loopback and a value between 1 and 10000')
    test, expected = SUITES[args.suite]
    env = dict(os.environ, CORE_BENCH_N=str(args.samples or 3000),
               CORE_BENCH_LIVE=args.suite if args.suite in ('anonymous', 'prewarm') else '')
    root = Path(__file__).resolve().parents[1]
    cmd = ['cargo', 'test', '--offline', '--locked', '--lib', '-p', 'xjtu-login-core',
           f'routing::tests::benchmark::{test}', '--', '--ignored', '--exact', '--nocapture']
    result = subprocess.run(cmd, cwd=root, env=env, stdout=subprocess.PIPE, text=True)
    rows = [json.loads(line[6:]) for line in result.stdout.splitlines() if line.startswith('BENCH ')]
    for row in rows:
        print(json.dumps(row, separators=(',', ':'), sort_keys=True))
    if result.returncode:
        return result.returncode
    if len(rows) != expected or any(r['suite'] != args.suite for r in rows):
        print(f'Incomplete {args.suite} run: {len(rows)}/{expected} rows', file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
