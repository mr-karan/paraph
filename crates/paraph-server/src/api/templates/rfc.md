# RFC: Proposal title

## Context

Describe the problem, who experiences it, and the evidence for a change.

## Proposal

### Architecture

```mermaid
flowchart LR
    Client --> API
    API --> Queue
    Queue --> Worker
```

### Interface

```typescript
type JobReceipt = { id: string; acceptedAt: string };
```

### Trade-offs

| Option | Benefit | Cost |
| --- | --- | --- |
| Queue work | Absorbs bursts | Delays completion |
| Process inline | Immediate result | Ties up the request |

## Rollout

- [ ] Agree on success metrics.
- [ ] Pilot with one team.
- [ ] Review results before expanding.
