# STCP Quantum H1A Golden checkpoint

Date: 2026-12-11
Platform: Linux x86_64, devaus
Transport: STCP-TCP and STCP-UDP over loopback

## Connect/close churn

- Concurrent sessions per transport: 128
- Cycles: 100/100
- TCP sessions: 12800/12800
- UDP sessions: 12800/12800
- Total sessions: 25600/25600
- Duration: 907 seconds
- Final module refcnt: 0
- Result: PASS

## Endurance

- Concurrent sessions per transport: 128
- Rounds per session: 100
- TCP application data: 25 GiB bidirectional
- UDP application data: 1.5625 GiB bidirectional
- Total application data: 26.5625 GiB
- TCP aggregate goodput: 79.83 MiB/s
- UDP aggregate goodput: 19.42 MiB/s
- Duration: 469.728 seconds
- Memory samples: 426
- Memory sampling errors: 0
- SUnreclaim delta: +1.96 MiB
- Slab delta: +3.01 MiB
- Swap usage delta: 0 MiB
- Result: PASS

## Final kernel verification

- No matching lifetime, BUG, WARNING, KASAN or Oops messages
- Final module refcnt: 0
- No evidence of a substantial kernel memory leak
- Small memory leaks cannot be excluded

H1A Linux functional validation: PASS

Post-quantum cryptographic integration is not yet included
in this validation.
