#!/usr/bin/env python3
"""QMEM-01: local STCP echo sessions, explicit HNDL ABI verification and memory telemetry."""
import argparse
import concurrent.futures
import json
import os
import pathlib
import statistics
import subprocess
import time
from datetime import datetime, timezone
import run

KEYS = ('MemAvailable', 'Slab', 'SReclaimable', 'SUnreclaim', 'VmallocUsed', 'KernelStack', 'PageTables')

def sample():
    values = {}
    for line in pathlib.Path('/proc/meminfo').read_text().splitlines():
        key, value = line.split(':', 1)
        if key in KEYS:
            values[key] = int(value.split()[0])
    return values

def summarize(rows):
    result = {}
    for key in KEYS:
        v = [r['memory_kib'][key] for r in rows if key in r['memory_kib']]
        b = [r['memory_kib'][key] for r in rows if r['phase'] == 'baseline' and key in r['memory_kib']]
        f = [r['memory_kib'][key] for r in rows if r['phase'] == 'recovery' and key in r['memory_kib']]
        if v and b and f:
            baseline, final = statistics.median(b), statistics.median(f[-5:])
            result[key] = dict(baseline=baseline, min=min(v), max=max(v), final=final, delta=final-baseline)
    return result

def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--sessions', type=int, default=32, help='sessions per transport/security profile')
    p.add_argument('--parallel', type=int, default=1)
    p.add_argument('--rounds', type=int, default=4)
    p.add_argument('--tcp-bytes', type=int, default=1048576)
    p.add_argument('--udp-bytes', type=int, default=65536)
    p.add_argument('--port', type=int, default=21000)
    p.add_argument('--timeout', type=float, default=300)
    p.add_argument('--interval', type=float, default=1)
    p.add_argument('--baseline', type=float, default=5)
    p.add_argument('--recovery', type=float, default=60)
    p.add_argument('--out', type=pathlib.Path, required=True)
    p.add_argument('--max-unreclaim-delta-kib', type=int, help='optional host-wide screening threshold, not proof of leak')
    p.add_argument('--binary', type=pathlib.Path, default=pathlib.Path(__file__).resolve().parents[1]/'build/stcp-local')
    p.add_argument('--dry-run', action='store_true')
    a = p.parse_args()
    if min(a.sessions,a.parallel,a.rounds,a.tcp_bytes,a.udp_bytes,a.timeout,a.interval,a.baseline,a.recovery)<=0 or a.port<1024 or a.port+4*a.sessions-1>65535:
        p.error('invalid counts, durations or port range')
    plan = [(t,h) for t in ('tcp','udp') for h in (0,1)]
    if a.dry_run:
        print(plan, 'sessions/profile', a.sessions, 'parallel', a.parallel); return 0
    if not a.binary.is_file(): p.error('run make first')
    a.out.mkdir(parents=True, exist_ok=False)
    results=[]
    old=os.environ.get('STCP_QMEM_HNDL')
    try:
        for index,(transport,hndl) in enumerate(plan):
            name=f'{transport}-hndl-{hndl}'
            folder=a.out/name; folder.mkdir()
            rows=[]; sessions=[]
            os.environ['STCP_QMEM_HNDL']=str(hndl)
            with (folder/'memory.jsonl').open('w', buffering=1) as stream:
                def take(phase):
                    row=dict(utc=datetime.now(timezone.utc).isoformat(), monotonic=time.monotonic(), phase=phase, memory_kib=sample())
                    rows.append(row); stream.write(json.dumps(row)+'\n')
                def idle(phase, duration):
                    end=time.monotonic()+duration
                    while True:
                        take(phase)
                        remaining=end-time.monotonic()
                        if remaining<=0: break
                        time.sleep(min(a.interval,remaining))
                idle('baseline',a.baseline)
                size=a.tcp_bytes if transport=='tcp' else a.udp_bytes
                def session(i):
                    r=run.run_one(a.binary.resolve(),transport,'127.0.0.1',a.port+index*a.sessions+i,size,a.rounds,1,a.timeout,10)
                    r=run.enrich_result(r,size,a.rounds,1)
                    marker=f'HNDL_VERIFIED mode={hndl} bytes_each_way={size*a.rounds}'
                    if not all(marker in r[k] for k in ('client_output','server_output')):
                        r['status']='FAIL'; r['error']='Missing verified HNDL evidence: '+str(r['error'])
                    (folder/f'session-{i:04d}.json').write_text(json.dumps(r,indent=2)+'\n')
                    return {k:v for k,v in r.items() if not k.endswith('_output')}
                with concurrent.futures.ThreadPoolExecutor(max_workers=a.parallel) as pool:
                    pending={pool.submit(session,i) for i in range(a.sessions)}
                    while pending:
                        take('active')
                        done,pending=concurrent.futures.wait(pending,timeout=a.interval,return_when=concurrent.futures.FIRST_COMPLETED)
                        sessions.extend(f.result() for f in done)
                idle('recovery',a.recovery)
            metrics=summarize(rows)
            screen='NOT_EVALUATED'
            if a.max_unreclaim_delta_kib is not None:
                delta=metrics.get('SUnreclaim',{}).get('delta')
                screen='PASS' if delta is not None and delta<=a.max_unreclaim_delta_kib else 'FAIL'
            result=dict(profile=name, sessions=sessions, memory_kib=metrics, memory_screen=screen, status='PASS' if all(s['status']=='PASS' for s in sessions) and screen!='FAIL' else 'FAIL')
            results.append(result)
            (a.out/'summary.json').write_text(json.dumps(dict(profiles=results,complete=len(results)==4),indent=2)+'\n')
            print(name,result['status'],screen,json.dumps(metrics),flush=True)
    finally:
        if old is None: os.environ.pop('STCP_QMEM_HNDL',None)
        else: os.environ['STCP_QMEM_HNDL']=old
    return 0 if all(r['status']=='PASS' for r in results) else 1

if __name__=='__main__': raise SystemExit(main())
