The depot window closes once per shift. Late counts remain in the shift log for reconciliation.

```mermaid
flowchart LR
  Route --> Queue
  Queue --> Digest
  Queue --> ShiftLog
```

For a replay with n routes, measure how many delivered a count before the cutoff.

```math
C = \frac{n_{on-time}}{n}
```

Report coverage alongside the missing route list. A depot with four routes and one missing count needs a call even if the network average is high.
