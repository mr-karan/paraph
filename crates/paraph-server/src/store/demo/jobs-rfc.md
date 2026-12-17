We run a Redis cluster only for background jobs. In November a node restarted and we lost 312 order emails. Nobody noticed for two hours. This RFC moves those jobs into the Postgres database we already back up and monitor.

## Proposal

Add one `jobs` table. Workers claim rows with `FOR UPDATE SKIP LOCKED`, so two workers never pick up the same job.

```sql
SELECT id, payload FROM jobs
WHERE run_at <= now() AND attempts < 6
ORDER BY run_at, id
LIMIT 1 FOR UPDATE SKIP LOCKED;
```

A failed job retries five times. After that it stays in the table until someone looks at it.

## Rollout

| Team | Change | Week |
| --- | --- | --- |
| Checkout | Enqueue in the same transaction as the order | 1 |
| Email | Point the workers at Postgres | 2 |
| Platform | Turn off Redis | 4 |

## Risks

We peak at 40 jobs a second. The load test held 900 jobs a second for ten minutes. We used the order mix from [[incident-review]].

Long-running jobs hold back vacuum. Set a timeout on each worker and check the oldest open transaction during rollout. See [[oncall-runbook]].
